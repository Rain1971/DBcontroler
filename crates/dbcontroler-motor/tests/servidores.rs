//! Pruebas contra servidores reales. Están marcadas `#[ignore]`: se lanzan
//! con `cargo test -p dbcontroler-motor -- --ignored` y las variables:
//!
//! * `DBC_TEST_MYSQL=mysql://usuario:clave@127.0.0.1:53306/prueba`
//!   (MySQL o MariaDB)
//! * `DBC_TEST_PG=postgres://usuario:clave@127.0.0.1:55432/prueba`
//! * `DBC_TEST_MSSQL=mssql://sa:clave@127.0.0.1:51433/prueba`
//!
//! SQLite no necesita servidor: sus pruebas completas están en
//! `tests/sqlite.rs` y aquí solo la ida y vuelta común.
//! `scripts/servidores-prueba.sh` arranca instancias privadas de MariaDB y
//! PostgreSQL (carpeta temporal, puerto alto, solo 127.0.0.1) y exporta
//! las variables.
//! Si una variable no está, la prueba correspondiente se salta con un
//! aviso. Cada prueba usa nombres de tabla propios para poder ir en
//! paralelo.

use std::sync::Arc;
use std::time::Duration;

use dbcontroler_motor::controlador::{DestinoConexion, Sesion};
use dbcontroler_motor::edicion::{CambioFila, LoteCambios};
use dbcontroler_motor::ejecucion::{Control, Cupo, EventoEjecucion, Peticion, ResumenEjecucion};
use dbcontroler_motor::fachada::{ConfigServicio, OrigenExportacion, Servicio};
use dbcontroler_motor::introspeccion::{Ambito, RefObjeto, TipoObjeto, TipoRestriccion};
use dbcontroler_motor::perfil::{Autenticacion, PerfilConexion};
use dbcontroler_motor::rutas::Rutas;
use dbcontroler_motor::secretos::{LlaveroMemoria, Secreto, SecretosPerfil};
use dbcontroler_motor::transferencia::{AlFallarFila, Formato, OpcionesCsv, OpcionesExportacion, OpcionesImportacion, PlanImportacion};
use dbcontroler_motor::volcado::{OpcionesRestauracion, OpcionesVolcado};
use dbcontroler_motor::{Error, Motor, Valor, motores};
use dbcontroler_sql::RefTabla;

/// Perfil a partir de una URL `esquema://usuario:clave@host:puerto/base`.
fn perfil_de_url(url: &str, motor: Motor) -> (PerfilConexion, Option<Secreto>) {
    let (_, resto) = url.split_once("://").expect("URL sin esquema");
    let (credenciales, destino) = resto.rsplit_once('@').unwrap_or(("", resto));
    let (usuario, clave) = credenciales.split_once(':').unwrap_or((credenciales, ""));
    let (hostpuerto, base) = destino.split_once('/').unwrap_or((destino, ""));
    let (host, puerto) = hostpuerto.rsplit_once(':').map(|(h, p)| (h, p.parse().ok())).unwrap_or((hostpuerto, None));
    let mut p = PerfilConexion::nuevo("prueba", motor);
    p.host = host.into();
    p.puerto = puerto;
    p.usuario = usuario.into();
    p.base = base.into();
    (p, (!clave.is_empty()).then(|| Secreto::new(clave)))
}

fn variable(nombre: &str) -> Option<String> {
    let v = std::env::var(nombre).ok().filter(|v| !v.is_empty());
    if v.is_none() {
        eprintln!("{nombre} no está definida: prueba omitida");
    }
    v
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap()
}

/// Perfil y clave del servidor de un motor (si su variable está definida).
fn servidor(motor: Motor) -> Option<(PerfilConexion, Option<Secreto>)> {
    let var = match motor {
        Motor::MySql | Motor::MariaDb => "DBC_TEST_MYSQL",
        Motor::Postgres => "DBC_TEST_PG",
        Motor::SqlServer => "DBC_TEST_MSSQL",
        Motor::Sqlite => return None,
    };
    variable(var).map(|u| perfil_de_url(&u, motor))
}

async fn conectar(p: &PerfilConexion, c: &Option<Secreto>) -> Box<dyn Sesion> {
    dbcontroler_motor::iniciar();
    motores::controlador(p.motor).conectar(&DestinoConexion::directo(p.clone(), c.clone())).await.expect("conectar")
}

async fn ejecutar(s: &mut dyn Sesion, sql: &str) -> (ResumenEjecucion, Vec<EventoEjecucion>) {
    ejecutar_p(s, Peticion::new(sql)).await
}

async fn ejecutar_p(s: &mut dyn Sesion, p: Peticion) -> (ResumenEjecucion, Vec<EventoEjecucion>) {
    let (tx, rx) = async_channel::bounded(4096);
    let r = s.ejecutar(&p, &tx, &Control::new(Cupo::ilimitado())).await.expect("ejecutar");
    drop(tx);
    let mut v = Vec::new();
    while let Ok(e) = rx.recv().await {
        v.push(e);
    }
    (r, v)
}

/// Ejecuta y exige que no haya errores.
async fn bien(s: &mut dyn Sesion, sql: &str) -> Vec<Vec<Valor>> {
    let (r, ev) = ejecutar(s, sql).await;
    if let Some(e) = r.sentencias.iter().find_map(|x| x.error.as_ref()) {
        panic!("{sql}: {e:?}");
    }
    filas(&ev)
}

fn filas(eventos: &[EventoEjecucion]) -> Vec<Vec<Valor>> {
    eventos
        .iter()
        .filter_map(|e| match e {
            EventoEjecucion::Filas { filas, .. } => Some(filas.iter().map(|f| f.to_vec()).collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect()
}

// ───────────────────────────── Ida y vuelta ─────────────────────────────

/// Conecta, ejecuta un script con dos conjuntos y comprueba los eventos.
async fn ida_y_vuelta(motor: Motor, perfil: PerfilConexion, clave: Option<Secreto>) {
    dbcontroler_motor::iniciar();
    let c = motores::controlador(motor);
    let destino = DestinoConexion::directo(perfil, clave);
    let mut s = c.conectar(&destino).await.expect("conectar");
    let info = s.info().await.expect("info");
    assert!(!info.version_texto.is_empty());
    let (tx, rx) = async_channel::bounded(64);
    let mut p = Peticion::new("SELECT 1 AS uno; SELECT 'ñ' AS texto");
    p.tamano_lote = 1;
    let resumen = s.ejecutar(&p, &tx, &Control::new(Cupo::ilimitado())).await.expect("ejecutar");
    drop(tx);
    assert_eq!(resumen.sentencias.len(), 2);
    let mut filas = Vec::new();
    while let Ok(e) = rx.recv().await {
        if let EventoEjecucion::Filas { filas: f, .. } = e {
            filas.extend(f);
        }
    }
    assert_eq!(filas.len(), 2);
    assert!(matches!(filas[0][0], Valor::Entero(1)));
    assert_eq!(filas[1][0], Valor::Texto("ñ".into()));
    s.cerrar().await.expect("cerrar");
}

#[test]
fn sqlite_ida_y_vuelta() {
    let d = tempfile::tempdir().unwrap();
    let mut p = PerfilConexion::nuevo("prueba", Motor::Sqlite);
    p.archivo = Some(d.path().join("prueba.sqlite"));
    p.opciones.insert("crear".into(), "si".into());
    runtime().block_on(ida_y_vuelta(Motor::Sqlite, p, None));
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mysql_ida_y_vuelta() {
    if let Some(url) = variable("DBC_TEST_MYSQL") {
        let (p, c) = perfil_de_url(&url, Motor::MySql);
        runtime().block_on(ida_y_vuelta(Motor::MySql, p, c));
    }
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_ida_y_vuelta() {
    if let Some(url) = variable("DBC_TEST_PG") {
        let (p, c) = perfil_de_url(&url, Motor::Postgres);
        runtime().block_on(ida_y_vuelta(Motor::Postgres, p, c));
    }
}

#[test]
#[ignore = "necesita DBC_TEST_MSSQL"]
fn sqlserver_ida_y_vuelta() {
    if let Some(url) = variable("DBC_TEST_MSSQL") {
        let (p, c) = perfil_de_url(&url, Motor::SqlServer);
        runtime().block_on(ida_y_vuelta(Motor::SqlServer, p, c));
    }
}

#[test]
fn urls_de_prueba() {
    let (p, c) = perfil_de_url("postgres://ana:se:creta@127.0.0.1:55432/tienda", Motor::Postgres);
    assert_eq!((p.host.as_str(), p.puerto, p.usuario.as_str(), p.base.as_str()), ("127.0.0.1", Some(55432), "ana", "tienda"));
    assert_eq!(c.unwrap().exponer(), "se:creta");
}

// ───────────────────────────── Pruebas comunes ─────────────────────────────

/// SQL de cada motor para las pruebas comunes.
struct Guion {
    /// Consulta de N filas (`{n}`).
    serie: &'static str,
    /// Consulta que tarda unos 30 s.
    lenta: &'static str,
    /// Preparación antes de la consulta de serie (MySQL limita la recursión).
    antes_serie: Option<&'static str>,
}

fn guion(m: Motor) -> Guion {
    match m {
        Motor::Postgres => Guion { serie: "SELECT g, 'fila ' || g FROM generate_series(1, {n}) g", lenta: "SELECT pg_sleep(30)", antes_serie: None },
        Motor::SqlServer => Guion {
            serie: "WITH n AS (SELECT TOP ({n}) ROW_NUMBER() OVER (ORDER BY (SELECT NULL)) AS g FROM sys.all_objects a CROSS JOIN sys.all_objects b CROSS JOIN sys.all_objects c) SELECT g, CONCAT('fila ', g) FROM n",
            lenta: "WAITFOR DELAY '00:00:30'",
            antes_serie: None,
        },
        _ => Guion {
            serie: "WITH RECURSIVE n(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM n WHERE g < {n}) SELECT g, CONCAT('fila ', g) FROM n",
            lenta: "SELECT SLEEP(30)",
            antes_serie: Some("SET SESSION cte_max_recursion_depth = 2000000"),
        },
    }
}

/// Un millón de filas en streaming: el canal acotado frena al controlador
/// y el consumidor solo cuenta, así que nunca están todas en memoria.
async fn streaming(motor: Motor) {
    let Some((p, c)) = servidor(motor) else { return };
    let mut s = conectar(&p, &c).await;
    let g = guion(s.motor());
    if let Some(a) = g.antes_serie {
        // MariaDB usa otra variable; se ignora el error.
        let _ = ejecutar(s.as_mut(), a).await;
        let _ = ejecutar(s.as_mut(), "SET SESSION max_recursive_iterations = 2000000").await;
    }
    let n = 1_000_000;
    let (tx, rx) = async_channel::bounded(4);
    let consumidor = tokio::spawn(async move {
        let (mut filas, mut lotes, mut ultimo) = (0usize, 0usize, Valor::Nulo);
        while let Ok(e) = rx.recv().await {
            if let EventoEjecucion::Filas { filas: f, .. } = e {
                filas += f.len();
                lotes += 1;
                ultimo = f.last().unwrap()[0].clone();
            }
        }
        (filas, lotes, ultimo)
    });
    let mut pet = Peticion::new(g.serie.replace("{n}", &n.to_string()));
    pet.dividir = false;
    let r = s.ejecutar(&pet, &tx, &Control::new(Cupo::ilimitado())).await.unwrap();
    drop(tx);
    let (total, lotes, ultimo) = consumidor.await.unwrap();
    assert!(r.sentencias[0].error.is_none(), "{:?}", r.sentencias[0].error);
    assert_eq!(total, n);
    assert_eq!(lotes, n / 500);
    assert_eq!(ultimo, Valor::Entero(n as i64));
    assert_eq!(r.sentencias[0].devueltas, n as u64);
    s.cerrar().await.unwrap();
}

/// Cancelar una consulta larga deja la sesión utilizable.
async fn cancelacion(motor: Motor) {
    let Some((p, c)) = servidor(motor) else { return };
    let mut s = conectar(&p, &c).await;
    let g = guion(s.motor());
    let (tx, rx) = async_channel::bounded(16);
    let control = Control::new(Cupo::ilimitado());
    let c2 = control.cancelacion.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        c2.cancelar();
    });
    let inicio = std::time::Instant::now();
    let r = s.ejecutar(&Peticion::new(g.lenta), &tx, &control).await.unwrap();
    drop(tx);
    while rx.recv().await.is_ok() {}
    assert!(r.cancelada);
    assert!(inicio.elapsed() < Duration::from_secs(15), "{:?}", inicio.elapsed());
    assert!(s.viva().await);
    let f = bien(s.as_mut(), "SELECT 41 + 1").await;
    assert_eq!(f[0][0], Valor::Entero(42));
    // Tiempo límite por sentencia.
    let mut pet = Peticion::new(g.lenta);
    pet.tiempo_limite = Some(Duration::from_millis(300));
    let (r, _) = ejecutar_p(s.as_mut(), pet).await;
    assert!(r.sentencias[0].error.as_ref().unwrap().mensaje.contains("tiempo"));
    assert!(s.viva().await);
    s.cerrar().await.unwrap();
}

/// Transacciones explícitas, implícitas (sin autocommit) y escritas a mano.
async fn transacciones(motor: Motor, t: &str) {
    let Some((mut p, c)) = servidor(motor) else { return };
    let mut s = conectar(&p, &c).await;
    bien(s.as_mut(), &format!("DROP TABLE IF EXISTS {t}")).await;
    bien(s.as_mut(), &format!("CREATE TABLE {t} (id INT PRIMARY KEY, nombre VARCHAR(50))")).await;
    s.empezar(None).await.unwrap();
    bien(s.as_mut(), &format!("INSERT INTO {t} VALUES (1, 'Ana')")).await;
    s.deshacer().await.unwrap();
    assert_eq!(bien(s.as_mut(), &format!("SELECT COUNT(*) FROM {t}")).await[0][0], Valor::Entero(0));
    let (r, _) = ejecutar(s.as_mut(), &format!("BEGIN; INSERT INTO {t} VALUES (2, 'Luis')")).await;
    assert!(r.transaccion_abierta);
    let (r, _) = ejecutar(s.as_mut(), "COMMIT").await;
    assert!(!r.transaccion_abierta);
    s.cerrar().await.unwrap();
    p.autocommit = false;
    let mut s = conectar(&p, &c).await;
    let (r, _) = ejecutar(s.as_mut(), &format!("UPDATE {t} SET nombre = 'Lucía' WHERE id = 2")).await;
    assert!(r.transaccion_abierta);
    s.deshacer().await.unwrap();
    assert_eq!(bien(s.as_mut(), &format!("SELECT nombre FROM {t} WHERE id = 2")).await[0][0], Valor::Texto("Luis".into()));
    // Un error dentro de una transacción en PostgreSQL la deja abortada:
    // sigue abierta hasta deshacerla.
    s.empezar(None).await.unwrap();
    let (r, _) = ejecutar(s.as_mut(), &format!("INSERT INTO {t} VALUES (2, 'repetida')")).await;
    assert!(r.sentencias[0].error.is_some());
    assert!(s.en_transaccion());
    s.deshacer().await.unwrap();
    bien(s.as_mut(), &format!("DROP TABLE {t}")).await;
    s.confirmar().await.ok();
    s.cerrar().await.unwrap();
    // Solo lectura impuesta por el servidor.
    p.autocommit = true;
    let mut normal = conectar(&p, &c).await;
    bien(normal.as_mut(), &format!("DROP TABLE IF EXISTS {t}_ro")).await;
    bien(normal.as_mut(), &format!("CREATE TABLE {t}_ro (a INT)")).await;
    p.solo_lectura = true;
    let mut s = conectar(&p, &c).await;
    assert!(s.info().await.unwrap().solo_lectura);
    let (r, _) = ejecutar(s.as_mut(), &format!("INSERT INTO {t}_ro VALUES (1)")).await;
    assert!(r.sentencias[0].error.is_some(), "una conexión de solo lectura no debe escribir");
    s.cerrar().await.unwrap();
    bien(normal.as_mut(), &format!("DROP TABLE {t}_ro")).await;
    normal.cerrar().await.unwrap();
}

/// Edición de filas con bloqueo optimista y RETURNING donde se admite.
async fn edicion(motor: Motor, t: &str) {
    let Some((p, c)) = servidor(motor) else { return };
    let mut s = conectar(&p, &c).await;
    let auto = match s.motor() {
        Motor::Postgres => "id SERIAL PRIMARY KEY",
        Motor::SqlServer => "id INT IDENTITY PRIMARY KEY",
        _ => "id INT AUTO_INCREMENT PRIMARY KEY",
    };
    bien(s.as_mut(), &format!("DROP TABLE IF EXISTS {t}")).await;
    bien(s.as_mut(), &format!("CREATE TABLE {t} ({auto}, nombre VARCHAR(50) NOT NULL, nota INT)")).await;
    bien(s.as_mut(), &format!("INSERT INTO {t} (nombre, nota) VALUES ('Ana', 7), ('Luis', NULL)")).await;
    let esquema = s.info().await.unwrap().esquema_actual;
    let tabla = RefTabla::new(esquema.as_deref(), t);
    let lote = LoteCambios {
        tabla: tabla.clone(),
        clave: vec!["id".into()],
        cambios: vec![
            CambioFila::Insertar { valores: vec![("nombre".into(), Valor::Texto("Marta".into()))] },
            CambioFila::Actualizar {
                clave: vec![("id".into(), Valor::Entero(2))],
                cambios: vec![("nota".into(), Valor::Entero(9))],
                originales: vec![("nota".into(), Valor::Nulo)],
            },
            CambioFila::Borrar { clave: vec![("id".into(), Valor::Entero(1))] },
        ],
        comprobar_originales: true,
        devolver_filas: true,
    };
    let r = s.aplicar(&lote).await.unwrap();
    assert_eq!((r.insertadas, r.actualizadas, r.borradas), (1, 1, 1));
    if s.motor() != Motor::MySql {
        assert!(r.filas[0].iter().any(|(c, v)| c == "id" && *v == Valor::Entero(3)), "{:?}", r.filas);
    }
    // Otro la cambió entretanto: no se guarda nada.
    let lote = LoteCambios {
        cambios: vec![
            CambioFila::Insertar { valores: vec![("nombre".into(), Valor::Texto("Nadie".into()))] },
            CambioFila::Actualizar {
                clave: vec![("id".into(), Valor::Entero(2))],
                cambios: vec![("nota".into(), Valor::Entero(1))],
                originales: vec![("nota".into(), Valor::Entero(5))],
            },
        ],
        devolver_filas: false,
        ..lote
    };
    assert!(matches!(s.aplicar(&lote).await, Err(Error::FilaCambiada { .. })));
    assert_eq!(bien(s.as_mut(), &format!("SELECT COUNT(*) FROM {t}")).await[0][0], Valor::Entero(2));
    bien(s.as_mut(), &format!("DROP TABLE {t}")).await;
    s.cerrar().await.unwrap();
}

/// Plan de ejecución estimado y real.
async fn plan(motor: Motor, t: &str) {
    let Some((p, c)) = servidor(motor) else { return };
    let mut s = conectar(&p, &c).await;
    bien(s.as_mut(), &format!("DROP TABLE IF EXISTS {t}")).await;
    bien(s.as_mut(), &format!("CREATE TABLE {t} (id INT PRIMARY KEY, nombre VARCHAR(50))")).await;
    bien(s.as_mut(), &format!("INSERT INTO {t} VALUES (1, 'a'), (2, 'b'), (3, 'c')")).await;
    let plan = s.plan(&format!("SELECT * FROM {t} WHERE nombre = 'b'"), false).await.unwrap();
    assert!(!plan.original.is_empty());
    let mut objetos = Vec::new();
    plan.raiz.recorrer(&mut |n| objetos.extend(n.objeto.clone()));
    assert!(objetos.iter().any(|o| o.ends_with(t)), "{objetos:?} {}", plan.original);
    let plan = s.plan(&format!("DELETE FROM {t} WHERE id = 2"), true).await.unwrap();
    assert!(plan.analizado, "{}", plan.original);
    // Analizar una modificación no cambia nada.
    assert_eq!(bien(s.as_mut(), &format!("SELECT COUNT(*) FROM {t}")).await[0][0], Valor::Entero(3));
    bien(s.as_mut(), &format!("DROP TABLE {t}")).await;
    s.cerrar().await.unwrap();
}

/// La fachada con perfiles y el llavero simulado: abrir, exportar,
/// importar, volcar y restaurar.
fn fachada(motor: Motor, t: &str) {
    let Some((mut p, c)) = servidor(motor) else { return };
    let d = tempfile::tempdir().unwrap();
    let (s, _eventos) = Servicio::iniciar(ConfigServicio {
        rutas: Rutas::en(&d.path().join("perfil")),
        llavero: Arc::new(LlaveroMemoria::new()),
        hilos: 2,
        capacidad_eventos: 8,
        maximo_historial: 100,
    })
    .unwrap();
    p.autenticacion = Autenticacion::Llavero;
    s.guardar_perfil(p.clone(), SecretosPerfil { base: c.clone(), ..Default::default() }).esperar_bloqueando().unwrap();
    let info = s.probar(p.clone(), SecretosPerfil::default()).esperar_bloqueando().unwrap();
    assert!(!info.version_texto.is_empty());
    let cx = s.abrir(p.id).esperar_bloqueando().unwrap();
    let recoger = |e: dbcontroler_motor::fachada::Ejecucion| {
        let mut v = Vec::new();
        while let Ok(x) = e.eventos.recv_blocking() {
            v.push(x);
        }
        let r = e.fin.esperar_bloqueando().unwrap();
        assert!(r.sentencias.iter().all(|x| x.error.is_none()), "{:?}", r.sentencias);
        filas(&v)
    };
    let mut drop = Peticion::new(format!("DROP TABLE IF EXISTS {t}"));
    drop.confirmada = true;
    recoger(s.ejecutar(cx.id, drop.clone(), Cupo::ilimitado()));
    recoger(s.ejecutar(
        cx.id,
        Peticion::new(format!(
            "CREATE TABLE {t} (id INT PRIMARY KEY, titulo VARCHAR(100) NOT NULL, precio DECIMAL(10,2), alta DATE);
             INSERT INTO {t} VALUES (1, 'La Regenta', 21.50, '1884-01-01'), (2, 'Niebla', 9.95, '1914-01-01')"
        )),
        Cupo::ilimitado(),
    ));
    let esquema = cx.info.esquema_actual.clone();
    let objeto = RefObjeto { base: cx.info.base_actual.clone(), esquema: esquema.clone(), nombre: t.into(), tipo: TipoObjeto::Tabla };
    // Exportar a CSV y volver a importarlo en otra tabla.
    let csv = d.path().join("libros.csv");
    let n = s
        .exportar(cx.id, OrigenExportacion::Tabla(objeto.clone()), OpcionesExportacion::new(Formato::Csv, motor.dialecto()), csv.clone(), None)
        .fin
        .esperar_bloqueando()
        .unwrap();
    assert_eq!(n, 2);
    let t2 = format!("{t}_copia");
    let mut drop2 = Peticion::new(format!("DROP TABLE IF EXISTS {t2}"));
    drop2.confirmada = true;
    recoger(s.ejecutar(cx.id, drop2, Cupo::ilimitado()));
    recoger(s.ejecutar(cx.id, Peticion::new(format!("CREATE TABLE {t2} (id INT PRIMARY KEY, titulo VARCHAR(100) NOT NULL, precio DECIMAL(10,2), alta DATE)")), Cupo::ilimitado()));
    let inf = s
        .importar(
            cx.id,
            PlanImportacion {
                archivo: csv,
                opciones: OpcionesImportacion { formato: Formato::Csv, csv: OpcionesCsv::default(), hoja: None, saltar: 0, binario: Default::default() },
                destino: RefTabla::new(esquema.as_deref(), &t2),
                correspondencias: vec![("id".into(), Some(0)), ("titulo".into(), Some(1)), ("precio".into(), Some(2)), ("alta".into(), Some(3))],
                crear: None,
                vaciar: false,
                filas_por_lote: 1,
                al_fallar: AlFallarFila::Detener,
            },
        )
        .fin
        .esperar_bloqueando()
        .unwrap();
    assert_eq!(inf.insertadas, 2);
    let f = recoger(s.ejecutar(cx.id, Peticion::new(format!("SELECT precio, alta FROM {t2} WHERE id = 1")), Cupo::ilimitado()));
    assert_eq!(f[0][0], Valor::Decimal("21.50".into()));
    assert_eq!(f[0][1], Valor::Fecha(chrono::NaiveDate::from_ymd_opt(1884, 1, 1).unwrap()));
    // Volcar las dos tablas, borrarlas y restaurarlas.
    let volcado = d.path().join("volcado.sql");
    let inf = s
        .volcar(
            cx.id,
            OpcionesVolcado {
                objetos: vec![objeto.clone(), RefObjeto { nombre: t2.clone(), ..objeto.clone() }],
                estructura: true,
                datos: true,
                borrar_antes: true,
                filas_por_insert: 100,
                transaccion: false,
                destino: volcado.clone(),
                base: None,
            },
        )
        .fin
        .esperar_bloqueando()
        .unwrap();
    assert_eq!(inf.filas, 4);
    recoger(s.ejecutar(cx.id, drop, Cupo::ilimitado()));
    let inf = s
        .restaurar(cx.id, OpcionesRestauracion { origen: volcado, continuar_si_falla: false, transaccion: false, base: None })
        .fin
        .esperar_bloqueando()
        .unwrap();
    assert!(inf.errores.is_empty(), "{:?}", inf.errores);
    let f = recoger(s.ejecutar(cx.id, Peticion::new(format!("SELECT titulo FROM {t} ORDER BY id")), Cupo::ilimitado()));
    assert_eq!(f[1][0], Valor::Texto("Niebla".into()));
    let mut fin = Peticion::new(format!("DROP TABLE {t}; DROP TABLE {t2}"));
    fin.confirmada = true;
    recoger(s.ejecutar(cx.id, fin, Cupo::ilimitado()));
    s.cerrar(cx.id).esperar_bloqueando().unwrap();
    s.apagar();
}

// ───────────────────────────── PostgreSQL ─────────────────────────────

const PG_ESQUEMA: &str = r#"
DROP SCHEMA IF EXISTS biblio CASCADE;
CREATE SCHEMA biblio;
SET search_path TO biblio;
CREATE TYPE genero AS ENUM ('novela', 'poesía', 'ensayo');
CREATE DOMAIN isbn13 AS char(13) CHECK (VALUE ~ '^[0-9]{13}$');
CREATE TABLE autores (id serial PRIMARY KEY, nombre text NOT NULL, nacimiento date);
COMMENT ON TABLE autores IS 'Personas que escriben';
CREATE TABLE libros (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    titulo varchar(200) NOT NULL,
    autor_id int REFERENCES autores(id) ON DELETE CASCADE,
    genero genero,
    isbn isbn13 UNIQUE,
    precio numeric(8,2) CHECK (precio >= 0),
    paginas int,
    doble int GENERATED ALWAYS AS (paginas * 2) STORED,
    etiquetas text[],
    ficha jsonb,
    alta timestamptz DEFAULT now()
);
COMMENT ON COLUMN libros.titulo IS 'Título completo';
CREATE INDEX libros_titulo ON libros (lower(titulo)) INCLUDE (precio) WHERE precio > 0;
CREATE VIEW caros AS SELECT titulo, precio FROM libros WHERE precio > 20;
CREATE MATERIALIZED VIEW por_autor AS SELECT autor_id, count(*) AS n FROM libros GROUP BY autor_id;
CREATE FUNCTION con_iva(p numeric, OUT total numeric) LANGUAGE sql IMMUTABLE AS $$ SELECT round(p * 1.04, 2) $$;
CREATE PROCEDURE subir(pct numeric) LANGUAGE plpgsql AS $$ BEGIN UPDATE libros SET precio = precio * (1 + pct / 100); END $$;
CREATE FUNCTION marcar() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.titulo := trim(NEW.titulo); RETURN NEW; END $$;
CREATE TRIGGER libros_limpia BEFORE INSERT OR UPDATE ON libros FOR EACH ROW EXECUTE FUNCTION marcar();
CREATE SEQUENCE socios_seq START 100 INCREMENT 5;
INSERT INTO autores (nombre, nacimiento) VALUES ('Benito Pérez Galdós', '1843-05-10'), ('Rosalía de Castro', '1837-02-24');
INSERT INTO libros (titulo, autor_id, genero, isbn, precio, paginas, etiquetas, ficha) VALUES
 ('  Fortunata y Jacinta ', 1, 'novela', '9788437604367', 25.90, 1200, '{clásico,"siglo XIX"}', '{"tapa": "blanda", "ejemplares": 3}'),
 ('Cantares gallegos', 2, 'poesía', '9788497403573', 12.00, 250, '{}', NULL);
ANALYZE;
"#;

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_tipos_raros() {
    runtime().block_on(async {
        let Some((p, c)) = servidor(Motor::Postgres) else { return };
        let mut s = conectar(&p, &c).await;
        let sql = "SELECT 123456789012345678901234567890.123456789::numeric AS n, 'NaN'::numeric AS nan, \
                   '2026-11-30 10:20:30.5+02'::timestamptz AS tz, '2026-11-30'::date AS d, '10:20'::time AS h, \
                   '{\"a\": [1, 2]}'::jsonb AS j, '\\xCAFE'::bytea AS b, NULL::int AS nulo, \
                   'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'::uuid AS u, ARRAY[1, NULL, 3] AS arr, ARRAY['x y', 'z'] AS txt, \
                   '1 day 02:03:04'::interval AS i, '192.168.0.1/24'::inet AS ip, true AS v, 1.5::float8 AS r, \
                   '2026-11-30 10:20:30'::timestamp AS ts, 'ñandú'::varchar AS t";
        let (_, ev) = ejecutar(s.as_mut(), sql).await;
        let f = &filas(&ev)[0];
        assert_eq!(f[0], Valor::Decimal("123456789012345678901234567890.123456789".into()));
        assert!(matches!(&f[1], Valor::Otro(_)));
        assert_eq!(f[2].mostrar(), "2026-11-30T08:20:30.500+00:00");
        assert_eq!(f[3], Valor::Fecha(chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()));
        assert_eq!(f[4], Valor::Hora(chrono::NaiveTime::from_hms_opt(10, 20, 0).unwrap()));
        assert_eq!(f[5], Valor::json(serde_json::json!({"a": [1, 2]})));
        assert_eq!(f[6], Valor::Binario(vec![0xCA, 0xFE]));
        assert_eq!(f[7], Valor::Nulo);
        assert_eq!(f[8], Valor::Uuid("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11".parse().unwrap()));
        assert_eq!(f[9], Valor::Lista(vec![Valor::Entero(1), Valor::Nulo, Valor::Entero(3)]));
        assert_eq!(f[10], Valor::Lista(vec![Valor::Texto("x y".into()), Valor::Texto("z".into())]));
        assert_eq!(f[11].mostrar(), "1 day 02:03:04");
        assert_eq!(f[12].mostrar(), "192.168.0.1/24");
        assert_eq!(f[13], Valor::Booleano(true));
        assert_eq!(f[14], Valor::Real(1.5));
        assert!(matches!(f[15], Valor::FechaHora(_)));
        assert_eq!(f[16], Valor::Texto("ñandú".into()));
        // Lo mismo con parámetros (protocolo binario).
        let mut pet = Peticion::new(format!("{sql}, $1::int8 AS p1, $2::text AS p2, $3::numeric AS p3, $4::int AS p4"));
        pet.parametros = vec![Valor::Entero(7), Valor::Texto("ñ".into()), Valor::Decimal("1.25".into()), Valor::Nulo];
        let (r, ev) = ejecutar_p(s.as_mut(), pet).await;
        assert!(r.sentencias[0].error.is_none(), "{:?}", r.sentencias[0].error);
        let g = &filas(&ev)[0];
        for i in [0, 3, 4, 5, 6, 7, 8, 9, 10, 13, 14, 16] {
            assert_eq!(g[i], f[i], "columna {i} en binario");
        }
        assert_eq!(g[2].mostrar(), "2026-11-30T08:20:30.500+00:00");
        assert_eq!(g[11].mostrar(), "1 day 02:03:04");
        assert_eq!(&g[17..], &[Valor::Entero(7), Valor::Texto("ñ".into()), Valor::Decimal("1.25".into()), Valor::Nulo]);
        // SELECT sin filas: llegan las columnas.
        let (_, ev) = ejecutar(s.as_mut(), "SELECT 1 AS a, 'x'::text AS b WHERE false").await;
        assert!(ev.iter().any(|e| matches!(e, EventoEjecucion::Columnas { columnas, .. } if columnas.len() == 2)));
        // Error con SQLSTATE y posición.
        let (r, _) = ejecutar(s.as_mut(), "SELECT * FROM no_existe").await;
        let e = r.sentencias[0].error.as_ref().unwrap();
        assert_eq!(e.sqlstate.as_deref(), Some("42P01"));
        assert_eq!(e.posicion, Some(15));
        s.cerrar().await.unwrap();
    });
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_introspeccion_y_ddl() {
    runtime().block_on(async {
        let Some((p, c)) = servidor(Motor::Postgres) else { return };
        let mut s = conectar(&p, &c).await;
        bien(s.as_mut(), PG_ESQUEMA).await;
        let bases = s.bases_de_datos().await.unwrap();
        assert!(bases.iter().any(|b| b.nombre == "prueba" && b.accesible));
        let esquemas = s.esquemas(None).await.unwrap();
        assert!(esquemas.iter().any(|e| e.nombre == "biblio" && !e.es_sistema));
        assert!(esquemas.iter().any(|e| e.nombre == "pg_catalog" && e.es_sistema));
        let ambito = Ambito::Esquema { base: None, esquema: "biblio".into() };
        let objetos = s.objetos(&ambito, &[]).await.unwrap();
        let tipo = |n: &str| objetos.iter().find(|o| o.objeto.nombre == n).map(|o| o.objeto.tipo);
        assert_eq!(tipo("libros"), Some(TipoObjeto::Tabla));
        assert_eq!(tipo("caros"), Some(TipoObjeto::Vista));
        assert_eq!(tipo("por_autor"), Some(TipoObjeto::VistaMaterializada));
        assert_eq!(tipo("con_iva"), Some(TipoObjeto::Funcion));
        assert_eq!(tipo("subir"), Some(TipoObjeto::Procedimiento));
        assert_eq!(tipo("libros_limpia"), Some(TipoObjeto::Disparador));
        assert_eq!(tipo("socios_seq"), Some(TipoObjeto::Secuencia));
        assert_eq!(tipo("libros_titulo"), Some(TipoObjeto::Indice));
        assert_eq!(tipo("genero"), Some(TipoObjeto::Tipo));
        assert_eq!(tipo("isbn13"), Some(TipoObjeto::Tipo));
        let libros = objetos.iter().find(|o| o.objeto.nombre == "libros").unwrap();
        assert_eq!(libros.filas_aprox, Some(2));
        assert!(libros.tamano_bytes.unwrap() > 0);

        let r = RefObjeto { base: None, esquema: Some("biblio".into()), nombre: "libros".into(), tipo: TipoObjeto::Tabla };
        let det = s.detalle_tabla(&r).await.unwrap();
        let col = |n: &str| det.columnas.iter().find(|c| c.nombre == n).unwrap();
        assert!(col("id").autoincremento);
        assert_eq!(col("titulo").tipo_servidor, "character varying(200)");
        assert_eq!(col("titulo").longitud, Some(200));
        assert_eq!(col("titulo").comentario.as_deref(), Some("Título completo"));
        assert_eq!(col("precio").precision, Some(8));
        assert_eq!(col("precio").escala, Some(2));
        assert_eq!(col("doble").generada.as_deref(), Some("(paginas * 2)"));
        assert_eq!(col("etiquetas").tipo, dbcontroler_motor::TipoLogico::Lista);
        assert_eq!(col("genero").tipo, dbcontroler_motor::TipoLogico::Texto);
        assert!(col("alta").defecto.as_deref().unwrap().contains("now()"));
        assert_eq!(det.clave_primaria.as_ref().unwrap().columnas, vec!["id"]);
        assert_eq!(det.foraneas[0].destino.nombre, "autores");
        assert_eq!(det.foraneas[0].al_borrar.as_deref(), Some("CASCADE"));
        assert!(det.restricciones.iter().any(|x| x.tipo == TipoRestriccion::Unica && x.columnas == ["isbn"]));
        assert!(
            det.restricciones.iter().any(|x| x.tipo == TipoRestriccion::Comprobacion && x.expresion.as_deref().is_some_and(|e| e.starts_with("precio >= "))),
            "{:?}",
            det.restricciones
        );
        let idx = det.indices.iter().find(|i| i.nombre == "libros_titulo").unwrap();
        assert_eq!(idx.columnas[0].expresion, "lower(titulo::text)");
        assert_eq!(idx.incluidas, vec!["precio"]);
        assert_eq!(idx.condicion.as_deref(), Some("precio > (0)::numeric"));
        assert_eq!(idx.metodo.as_deref(), Some("btree"));
        assert_eq!(det.disparadores[0].momento, "BEFORE");
        assert_eq!(det.disparadores[0].eventos, vec!["INSERT", "UPDATE"]);
        assert!(det.disparadores[0].por_fila);
        let autores = RefObjeto { nombre: "autores".into(), ..r.clone() };
        let det_a = s.detalle_tabla(&autores).await.unwrap();
        assert_eq!(det_a.referenciada_por[0].tabla.nombre, "libros");
        assert_eq!(det_a.resumen.comentario.as_deref(), Some("Personas que escriben"));

        let ddl = s.ddl(&r).await.unwrap();
        assert!(ddl.contains("CREATE TABLE biblio.libros"), "{ddl}");
        assert!(ddl.contains("GENERATED ALWAYS AS IDENTITY"));
        assert!(ddl.contains("GENERATED ALWAYS AS ((paginas * 2)) STORED"));
        assert!(ddl.contains("CREATE INDEX libros_titulo"));
        assert!(ddl.contains("COMMENT ON COLUMN biblio.libros.titulo"));
        assert!(ddl.contains("CREATE TRIGGER libros_limpia"));
        let vista = s.ddl(&RefObjeto { nombre: "caros".into(), tipo: TipoObjeto::Vista, ..r.clone() }).await.unwrap();
        assert!(vista.starts_with("CREATE OR REPLACE VIEW biblio.caros AS"));
        let f = s.ddl(&RefObjeto { nombre: "con_iva".into(), tipo: TipoObjeto::Funcion, ..r.clone() }).await.unwrap();
        assert!(f.contains("CREATE OR REPLACE FUNCTION biblio.con_iva"));
        let rut = s.detalle_rutina(&RefObjeto { nombre: "con_iva".into(), tipo: TipoObjeto::Funcion, ..r.clone() }).await.unwrap();
        assert_eq!(rut.parametros.len(), 2);
        assert_eq!(rut.parametros[1].modo, "OUT");
        assert_eq!(rut.lenguaje.as_deref(), Some("sql"));
        assert_eq!(rut.determinista, Some(true));
        let seq = s.detalle_secuencia(&RefObjeto { nombre: "socios_seq".into(), tipo: TipoObjeto::Secuencia, ..r.clone() }).await.unwrap();
        assert_eq!((seq.inicio, seq.incremento), (100, 5));
        let seq_id = s.detalle_secuencia(&RefObjeto { nombre: "autores_id_seq".into(), tipo: TipoObjeto::Secuencia, ..r.clone() }).await.unwrap();
        assert_eq!(seq_id.propietaria.as_deref(), Some("autores.id"));
        let enumerado = s.ddl(&RefObjeto { nombre: "genero".into(), tipo: TipoObjeto::Tipo, ..r.clone() }).await.unwrap();
        assert_eq!(enumerado, "CREATE TYPE biblio.genero AS ENUM ('novela', 'poesía', 'ensayo');\n");
        // El DDL reconstruido se puede volver a ejecutar.
        bien(s.as_mut(), "CREATE SCHEMA IF NOT EXISTS biblio2").await;
        bien(s.as_mut(), &ddl.replace("biblio.libros", "biblio2.libros_copia").replace("libros_titulo", "libros_copia_titulo").replace("libros_limpia", "libros_copia_limpia").replace("libros_pkey", "lc_pkey").replace("libros_isbn_key", "lc_isbn").replace("libros_precio_check", "lc_precio").replace("libros_autor_id_fkey", "lc_autor")).await;
        bien(s.as_mut(), "DROP SCHEMA biblio2 CASCADE").await;

        let cat = s.catalogo(&ambito).await.unwrap();
        let t = cat.tabla(Some("biblio"), "libros").unwrap();
        assert_eq!(t.clave_primaria(), vec!["id"]);
        assert_eq!(t.foraneas[0].columnas_destino, vec!["id"]);
        assert!(cat.rutinas.iter().any(|r| r.nombre == "con_iva" && r.firma.contains("p numeric")));
        assert_eq!(cat.esquema_por_defecto.as_deref(), Some("biblio"));
        assert_eq!(s.contar_filas(&r, &Control::new(Cupo::ilimitado())).await.unwrap(), 2);
        // Cambiar de esquema.
        s.usar(&ambito).await.unwrap();
        assert_eq!(bien(s.as_mut(), "SELECT count(*) FROM autores").await[0][0], Valor::Entero(2));
        bien(s.as_mut(), "DROP SCHEMA biblio CASCADE").await;
        s.cerrar().await.unwrap();
    });
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_streaming_un_millon() {
    runtime().block_on(streaming(Motor::Postgres));
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_cancelacion() {
    runtime().block_on(cancelacion(Motor::Postgres));
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_transacciones() {
    runtime().block_on(transacciones(Motor::Postgres, "pg_trans"));
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_edicion() {
    runtime().block_on(edicion(Motor::Postgres, "pg_edicion"));
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_plan() {
    runtime().block_on(plan(Motor::Postgres, "pg_plan"));
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_fachada() {
    fachada(Motor::Postgres, "pg_fachada");
}

// ───────────────────────────── MySQL y MariaDB ─────────────────────────────

const MY_ESQUEMA: &str = r#"
DROP TABLE IF EXISTS my_libros;
DROP TABLE IF EXISTS my_autores;
DROP VIEW IF EXISTS my_caros;
DROP PROCEDURE IF EXISTS my_subir;
DROP FUNCTION IF EXISTS my_con_iva;
CREATE TABLE my_autores (id INT AUTO_INCREMENT PRIMARY KEY, nombre VARCHAR(100) NOT NULL) COMMENT 'Personas que escriben';
CREATE TABLE my_libros (
    id INT AUTO_INCREMENT PRIMARY KEY,
    titulo VARCHAR(200) NOT NULL COMMENT 'Título completo',
    autor_id INT,
    isbn CHAR(13) UNIQUE,
    precio DECIMAL(8,2) CHECK (precio >= 0),
    paginas INT,
    doble INT AS (paginas * 2) STORED,
    KEY my_libros_titulo (titulo(20), precio DESC),
    CONSTRAINT my_libros_autor FOREIGN KEY (autor_id) REFERENCES my_autores (id) ON DELETE CASCADE
) ENGINE=InnoDB;
CREATE VIEW my_caros AS SELECT titulo, precio FROM my_libros WHERE precio > 20;
DELIMITER //
CREATE PROCEDURE my_subir(IN pct DECIMAL(5,2)) BEGIN UPDATE my_libros SET precio = precio * (1 + pct / 100); END//
CREATE FUNCTION my_con_iva(p DECIMAL(10,2)) RETURNS DECIMAL(10,2) DETERMINISTIC RETURN ROUND(p * 1.04, 2)//
CREATE TRIGGER my_libros_limpia BEFORE INSERT ON my_libros FOR EACH ROW BEGIN SET NEW.titulo = TRIM(NEW.titulo); END//
DELIMITER ;
INSERT INTO my_autores (nombre) VALUES ('Benito Pérez Galdós'), ('Rosalía de Castro');
INSERT INTO my_libros (titulo, autor_id, isbn, precio, paginas) VALUES ('  Fortunata y Jacinta ', 1, '9788437604367', 25.90, 1200), ('Cantares gallegos', 2, '9788497403573', 12.00, 250);
ANALYZE TABLE my_libros, my_autores;
"#;

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mysql_tipos_raros() {
    runtime().block_on(async {
        let Some((p, c)) = servidor(Motor::MySql) else { return };
        let mut s = conectar(&p, &c).await;
        bien(s.as_mut(), "DROP TABLE IF EXISTS my_tipos").await;
        bien(
            s.as_mut(),
            "CREATE TABLE my_tipos (d DECIMAL(65,30), ts TIMESTAMP(3) NULL, dt DATETIME(6), j JSON, b BLOB, n INT NULL, \
             e ENUM('rojo','verde'), u BIGINT UNSIGNED, bits BIT(10), t TIME, ok BOOLEAN, txt VARCHAR(20), f DOUBLE, y YEAR)",
        )
        .await;
        bien(
            s.as_mut(),
            "INSERT INTO my_tipos VALUES (12345678901234567890.123456789012345678901234567890, '2026-11-30 10:20:30.500', \
             '2026-11-30 10:20:30.123456', '{\"a\": [1, 2]}', X'CAFE', NULL, 'verde', 18446744073709551615, b'1000000001', \
             '-12:30:00', TRUE, 'ñandú', 1.5, 2026)",
        )
        .await;
        let sql = "SELECT d, ts, dt, j, b, n, e, u, bits, t, ok, txt, f, y FROM my_tipos";
        let f = bien(s.as_mut(), sql).await.remove(0);
        assert_eq!(f[0], Valor::Decimal("12345678901234567890.123456789012345678901234567890".into()));
        // TIMESTAMP: la hora de pared de la sesión, como la da el servidor.
        assert_eq!(f[1].mostrar(), "2026-11-30 10:20:30.500");
        assert_eq!(f[2].mostrar(), "2026-11-30 10:20:30.123456");
        // MariaDB guarda JSON como texto con comprobación.
        assert!(matches!(&f[3], Valor::Json(j) if j["a"][1] == 2) || f[3] == Valor::Texto("{\"a\": [1, 2]}".into()), "{:?}", f[3]);
        assert_eq!(f[4], Valor::Binario(vec![0xCA, 0xFE]));
        assert_eq!(f[5], Valor::Nulo);
        assert_eq!(f[6], Valor::Texto("verde".into()));
        assert_eq!(f[7], Valor::EnteroSinSigno(u64::MAX));
        assert_eq!(f[8], Valor::EnteroSinSigno(513));
        assert!(matches!(&f[9], Valor::Otro(o) if o.texto == "-12:30:00"));
        assert_eq!(f[10], Valor::Booleano(true));
        assert_eq!(f[11], Valor::Texto("ñandú".into()));
        assert_eq!(f[12], Valor::Real(1.5));
        assert_eq!(f[13], Valor::Entero(2026));
        // Con parámetros (protocolo binario).
        let mut pet = Peticion::new(format!("{sql} WHERE txt = ? AND n IS NULL AND ? = 7"));
        pet.parametros = vec![Valor::Texto("ñandú".into()), Valor::Entero(7)];
        let (r, ev) = ejecutar_p(s.as_mut(), pet).await;
        assert!(r.sentencias[0].error.is_none(), "{:?}", r.sentencias[0].error);
        let g = filas(&ev).remove(0);
        for i in [0, 1, 4, 5, 6, 7, 8, 10, 11, 12, 13] {
            assert_eq!(g[i], f[i], "columna {i} en binario");
        }
        // Errores con número y SQLSTATE.
        let (r, _) = ejecutar(s.as_mut(), "SELECT * FROM no_existe").await;
        let e = r.sentencias[0].error.as_ref().unwrap();
        assert_eq!(e.codigo, Some(1146));
        assert_eq!(e.sqlstate.as_deref(), Some("42S02"));
        // Varios conjuntos de un procedimiento.
        bien(s.as_mut(), "DROP PROCEDURE IF EXISTS my_dos").await;
        bien(s.as_mut(), "CREATE PROCEDURE my_dos() BEGIN SELECT 1 AS a; SELECT 2 AS b, 3 AS c; END").await;
        let (_, ev) = ejecutar(s.as_mut(), "CALL my_dos()").await;
        assert_eq!(ev.iter().filter(|e| matches!(e, EventoEjecucion::Columnas { .. })).count(), 2);
        assert_eq!(filas(&ev), vec![vec![Valor::Entero(1)], vec![Valor::Entero(2), Valor::Entero(3)]]);
        // `||` es OR, como en el cliente de MySQL (sin PIPES_AS_CONCAT).
        assert_eq!(bien(s.as_mut(), "SELECT 0 || 1").await[0][0], Valor::Entero(1));
        bien(s.as_mut(), "DROP PROCEDURE my_dos; DROP TABLE my_tipos").await;
        s.cerrar().await.unwrap();
    });
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mysql_introspeccion_y_ddl() {
    runtime().block_on(async {
        let Some((p, c)) = servidor(Motor::MySql) else { return };
        let mut s = conectar(&p, &c).await;
        let info = s.info().await.unwrap();
        bien(s.as_mut(), MY_ESQUEMA).await;
        assert_eq!(bien(s.as_mut(), "SELECT titulo FROM my_libros WHERE id = 1").await[0][0], Valor::Texto("Fortunata y Jacinta".into()));
        let esquemas = s.esquemas(None).await.unwrap();
        assert!(esquemas.iter().any(|e| e.nombre == "prueba" && !e.es_sistema));
        let ambito = Ambito::Esquema { base: None, esquema: "prueba".into() };
        let objetos = s.objetos(&ambito, &[]).await.unwrap();
        let tipo = |n: &str| objetos.iter().find(|o| o.objeto.nombre == n).map(|o| o.objeto.tipo);
        assert_eq!(tipo("my_libros"), Some(TipoObjeto::Tabla));
        assert_eq!(tipo("my_caros"), Some(TipoObjeto::Vista));
        assert_eq!(tipo("my_subir"), Some(TipoObjeto::Procedimiento));
        assert_eq!(tipo("my_con_iva"), Some(TipoObjeto::Funcion));
        assert_eq!(tipo("my_libros_limpia"), Some(TipoObjeto::Disparador));
        assert_eq!(tipo("my_libros_titulo"), Some(TipoObjeto::Indice));
        let r = RefObjeto { base: None, esquema: Some("prueba".into()), nombre: "my_libros".into(), tipo: TipoObjeto::Tabla };
        let det = s.detalle_tabla(&r).await.unwrap();
        let col = |n: &str| det.columnas.iter().find(|c| c.nombre == n).unwrap();
        assert!(col("id").autoincremento);
        assert_eq!(col("titulo").tipo_servidor, "varchar(200)");
        assert_eq!(col("titulo").longitud, Some(200));
        assert_eq!(col("titulo").comentario.as_deref(), Some("Título completo"));
        assert_eq!(col("precio").precision, Some(8));
        assert_eq!(col("doble").generada.as_deref().map(|g| g.replace('`', "")), Some("paginas * 2".into()));
        assert_eq!(det.clave_primaria.as_ref().unwrap().columnas, vec!["id"]);
        assert_eq!(det.foraneas[0].destino.nombre, "my_autores");
        assert_eq!(det.foraneas[0].al_borrar.as_deref(), Some("CASCADE"));
        assert!(det.restricciones.iter().any(|x| x.tipo == TipoRestriccion::Unica && x.columnas == ["isbn"]));
        assert!(det.restricciones.iter().any(|x| x.tipo == TipoRestriccion::Comprobacion), "{:?}", det.restricciones);
        let idx = det.indices.iter().find(|i| i.nombre == "my_libros_titulo").unwrap();
        assert_eq!(idx.columnas[0].expresion, "titulo(20)");
        assert_eq!(det.disparadores[0].momento, "BEFORE");
        assert!(det.opciones.iter().any(|(k, v)| k == "ENGINE" && v == "InnoDB"));
        let autores = RefObjeto { nombre: "my_autores".into(), ..r.clone() };
        let det_a = s.detalle_tabla(&autores).await.unwrap();
        assert_eq!(det_a.referenciada_por[0].tabla.nombre, "my_libros");
        assert_eq!(det_a.resumen.comentario.as_deref(), Some("Personas que escriben"));
        let ddl = s.ddl(&r).await.unwrap();
        assert!(ddl.starts_with("CREATE TABLE `my_libros`"), "{ddl}");
        assert!(ddl.contains("CREATE DEFINER"));
        let rut = s.detalle_rutina(&RefObjeto { nombre: "my_con_iva".into(), tipo: TipoObjeto::Funcion, ..r.clone() }).await.unwrap();
        assert_eq!(rut.parametros[0].nombre.as_deref(), Some("p"));
        assert_eq!(rut.retorno.as_deref(), Some("decimal(10,2)"));
        assert_eq!(rut.determinista, Some(true));
        assert!(rut.definicion.unwrap().contains("ROUND"));
        let cat = s.catalogo(&ambito).await.unwrap();
        assert_eq!(cat.dialecto, info.motor.dialecto());
        let t = cat.tabla(None, "my_libros").unwrap();
        assert_eq!(t.clave_primaria(), vec!["id"]);
        assert_eq!(t.foraneas[0].destino.nombre, "my_autores");
        assert!(cat.rutinas.iter().any(|r| r.nombre == "my_con_iva" && r.firma.contains("p decimal(10,2)")));
        assert_eq!(s.contar_filas(&r, &Control::new(Cupo::ilimitado())).await.unwrap(), 2);
        bien(s.as_mut(), "DROP VIEW my_caros; DROP TABLE my_libros; DROP TABLE my_autores; DROP PROCEDURE my_subir; DROP FUNCTION my_con_iva").await;
        s.cerrar().await.unwrap();
    });
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mysql_streaming_un_millon() {
    runtime().block_on(streaming(Motor::MySql));
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mysql_cancelacion() {
    runtime().block_on(cancelacion(Motor::MySql));
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mysql_transacciones() {
    runtime().block_on(transacciones(Motor::MySql, "my_trans"));
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mysql_edicion() {
    runtime().block_on(edicion(Motor::MySql, "my_edicion"));
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mysql_plan() {
    runtime().block_on(plan(Motor::MySql, "my_plan"));
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mysql_fachada() {
    fachada(Motor::MySql, "my_fachada");
}

// ───────────────────────────── SQL Server ─────────────────────────────

#[test]
#[ignore = "necesita DBC_TEST_MSSQL"]
fn sqlserver_streaming_un_millon() {
    runtime().block_on(streaming(Motor::SqlServer));
}

#[test]
#[ignore = "necesita DBC_TEST_MSSQL"]
fn sqlserver_cancelacion() {
    runtime().block_on(cancelacion(Motor::SqlServer));
}

#[test]
#[ignore = "necesita DBC_TEST_MSSQL"]
fn sqlserver_transacciones() {
    runtime().block_on(transacciones(Motor::SqlServer, "ms_trans"));
}

#[test]
#[ignore = "necesita DBC_TEST_MSSQL"]
fn sqlserver_edicion() {
    runtime().block_on(edicion(Motor::SqlServer, "ms_edicion"));
}

#[test]
#[ignore = "necesita DBC_TEST_MSSQL"]
fn sqlserver_plan() {
    runtime().block_on(plan(Motor::SqlServer, "ms_plan"));
}

#[test]
#[ignore = "necesita DBC_TEST_MSSQL"]
fn sqlserver_fachada() {
    fachada(Motor::SqlServer, "ms_fachada");
}

#[test]
#[ignore = "necesita DBC_TEST_MSSQL"]
fn sqlserver_tipos_e_introspeccion() {
    runtime().block_on(async {
        let Some((p, c)) = servidor(Motor::SqlServer) else { return };
        let mut s = conectar(&p, &c).await;
        bien(s.as_mut(), "IF OBJECT_ID('dbo.ms_tipos') IS NOT NULL DROP TABLE dbo.ms_tipos").await;
        bien(
            s.as_mut(),
            "CREATE TABLE dbo.ms_tipos (id INT IDENTITY PRIMARY KEY, d DECIMAL(38,10), dto DATETIMEOFFSET, dt2 DATETIME2, \
             u UNIQUEIDENTIFIER, b VARBINARY(MAX), t NVARCHAR(50), ok BIT, m MONEY, x XML, n INT NULL)",
        )
        .await;
        bien(
            s.as_mut(),
            "INSERT INTO dbo.ms_tipos (d, dto, dt2, u, b, t, ok, m, x) VALUES (1234567890123456789012345678.1234567890, \
             '2026-11-30 10:20:30 +02:00', '2026-11-30 10:20:30.1234567', 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11', 0xCAFE, N'ñandú', 1, 12.3456, '<a>1</a>')",
        )
        .await;
        let f = bien(s.as_mut(), "SELECT d, dto, dt2, u, b, t, ok, m, x, n FROM dbo.ms_tipos").await.remove(0);
        assert_eq!(f[0], Valor::Decimal("1234567890123456789012345678.1234567890".into()));
        assert_eq!(f[1].mostrar(), "2026-11-30T10:20:30+02:00");
        assert!(matches!(f[2], Valor::FechaHora(_)));
        assert_eq!(f[3], Valor::Uuid("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11".parse().unwrap()));
        assert_eq!(f[4], Valor::Binario(vec![0xCA, 0xFE]));
        assert_eq!(f[5], Valor::Texto("ñandú".into()));
        assert_eq!(f[6], Valor::Booleano(true));
        assert_eq!(f[7], Valor::Decimal("12.3456".into()));
        assert_eq!(f[9], Valor::Nulo);
        let r = RefObjeto { base: None, esquema: Some("dbo".into()), nombre: "ms_tipos".into(), tipo: TipoObjeto::Tabla };
        let det = s.detalle_tabla(&r).await.unwrap();
        assert!(det.columnas[0].autoincremento);
        assert_eq!(det.clave_primaria.unwrap().columnas, vec!["id"]);
        assert!(s.ddl(&r).await.unwrap().contains("CREATE TABLE [dbo].[ms_tipos]"));
        let (r2, ev) = ejecutar(s.as_mut(), "PRINT 'hola'; SELECT 1 AS a; SELECT 2 AS b").await;
        assert!(r2.sentencias.iter().all(|x| x.error.is_none()));
        assert!(ev.iter().any(|e| matches!(e, EventoEjecucion::Mensaje { texto, .. } if texto == "hola")));
        bien(s.as_mut(), "DROP TABLE dbo.ms_tipos").await;
        s.cerrar().await.unwrap();
    });
}
