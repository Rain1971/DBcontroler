//! Pruebas de regresión de errores encontrados en la revisión: tipos que
//! hacían caer la sesión, claves que se reescribían en otra forma,
//! volcados que no se podían restaurar y comprobaciones de seguridad.
//!
//! Las de SQLite se lanzan siempre. Las de MariaDB y PostgreSQL necesitan
//! `DBC_TEST_MYSQL` y `DBC_TEST_PG` (ver `tests/servidores.rs` y
//! `scripts/servidores-prueba.sh`) y están marcadas `#[ignore]`.

use std::sync::Arc;

use dbcontroler_motor::controlador::{DestinoConexion, Sesion};
use dbcontroler_motor::edicion::{CambioFila, LoteCambios};
use dbcontroler_motor::ejecucion::{Control, Cupo, EventoEjecucion, OrigenPeticion, Peticion};
use dbcontroler_motor::fachada::{ConfigServicio, IdConexion, OrigenExportacion, Servicio};
use dbcontroler_motor::introspeccion::{RefObjeto, TipoObjeto};
use dbcontroler_motor::perfil::{Autenticacion, Entorno, PerfilConexion};
use dbcontroler_motor::rutas::Rutas;
use dbcontroler_motor::secretos::{LlaveroMemoria, Secreto, SecretosPerfil};
use dbcontroler_motor::transferencia::{AlFallarFila, Formato, OpcionesCsv, OpcionesExportacion, OpcionesImportacion, PlanImportacion};
use dbcontroler_motor::volcado::{OpcionesRestauracion, OpcionesVolcado};
use dbcontroler_motor::{Error, Motor, Valor, motores};
use dbcontroler_sql::RefTabla;

// ───────────────────────────── Ayudas ─────────────────────────────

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

fn servidor(motor: Motor) -> Option<(PerfilConexion, Option<Secreto>)> {
    let var = match motor {
        Motor::MySql | Motor::MariaDb => "DBC_TEST_MYSQL",
        Motor::Postgres => "DBC_TEST_PG",
        _ => return None,
    };
    match std::env::var(var).ok().filter(|v| !v.is_empty()) {
        Some(u) => Some(perfil_de_url(&u, motor)),
        None => {
            eprintln!("{var} no está definida: prueba omitida");
            None
        }
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap()
}

async fn conectar(p: &PerfilConexion, c: &Option<Secreto>) -> Box<dyn Sesion> {
    dbcontroler_motor::iniciar();
    motores::controlador(p.motor).conectar(&DestinoConexion::directo(p.clone(), c.clone())).await.expect("conectar")
}

/// Ejecuta y devuelve las filas y el primer error.
async fn ejecutar(s: &mut dyn Sesion, p: Peticion) -> (Vec<Vec<Valor>>, Option<String>) {
    let (tx, rx) = async_channel::bounded(4096);
    let r = s.ejecutar(&p, &tx, &Control::new(Cupo::ilimitado())).await;
    drop(tx);
    let mut filas = Vec::new();
    while let Ok(e) = rx.recv().await {
        if let EventoEjecucion::Filas { filas: f, .. } = e {
            filas.extend(f.iter().map(|x| x.to_vec()));
        }
    }
    let error = match r {
        Ok(r) => r.sentencias.iter().find_map(|x| x.error.as_ref().map(|e| e.mensaje.clone())),
        Err(e) => Some(e.to_string()),
    };
    (filas, error)
}

async fn bien(s: &mut dyn Sesion, sql: &str) -> Vec<Vec<Valor>> {
    let (f, e) = ejecutar(s, Peticion::new(sql)).await;
    if let Some(e) = e {
        panic!("{sql}: {e}");
    }
    f
}

/// Servicio con un perfil guardado y abierto.
fn servicio(p: &PerfilConexion, c: &Option<Secreto>, d: &std::path::Path) -> (Servicio, IdConexion, Option<String>) {
    let (s, _eventos) = Servicio::iniciar(ConfigServicio {
        rutas: Rutas::en(&d.join("perfil")),
        llavero: Arc::new(LlaveroMemoria::new()),
        hilos: 2,
        capacidad_eventos: 8,
        maximo_historial: 100,
    })
    .unwrap();
    let mut p = p.clone();
    if p.motor != Motor::Sqlite {
        p.autenticacion = Autenticacion::Llavero;
    }
    s.guardar_perfil(p.clone(), SecretosPerfil { base: c.clone(), ..Default::default() }).esperar_bloqueando().unwrap();
    let cx = s.abrir(p.id).esperar_bloqueando().unwrap();
    let esquema = cx.info.esquema_actual.clone();
    (s, cx.id, esquema)
}

/// Ejecuta por la fachada y devuelve filas o el error.
fn por_fachada(s: &Servicio, id: IdConexion, p: Peticion) -> Result<Vec<Vec<Valor>>, String> {
    let e = s.ejecutar(id, p, Cupo::ilimitado());
    let mut v = Vec::new();
    while let Ok(x) = e.eventos.recv_blocking() {
        if let EventoEjecucion::Filas { filas, .. } = x {
            v.extend(filas.iter().map(|f| f.to_vec()));
        }
    }
    match e.fin.esperar_bloqueando() {
        Ok(r) => match r.sentencias.iter().find_map(|x| x.error.as_ref()) {
            Some(e) => Err(e.mensaje.clone()),
            None => Ok(v),
        },
        Err(e) => Err(e.to_string()),
    }
}

fn confirmada(sql: impl Into<String>) -> Peticion {
    let mut p = Peticion::new(sql);
    p.confirmada = true;
    p
}

/// Vuelca unas tablas con estructura y datos (borrando antes) y restaura.
fn volcar_y_restaurar(s: &Servicio, id: IdConexion, objetos: Vec<RefObjeto>, archivo: std::path::PathBuf) -> Vec<(u64, String)> {
    s.volcar(
        id,
        OpcionesVolcado {
            objetos,
            estructura: true,
            datos: true,
            borrar_antes: true,
            filas_por_insert: 100,
            transaccion: false,
            destino: archivo.clone(),
            base: None,
        },
    )
    .fin
    .esperar_bloqueando()
    .unwrap();
    s.restaurar(id, OpcionesRestauracion { origen: archivo, continuar_si_falla: true, transaccion: false, base: None })
        .fin
        .esperar_bloqueando()
        .unwrap()
        .errores
}

fn tabla(nombre: &str, esquema: Option<String>) -> RefObjeto {
    RefObjeto { base: None, esquema, nombre: nombre.into(), tipo: TipoObjeto::Tabla }
}

// ───────────────────────────── SQLite ─────────────────────────────

fn sqlite() -> (tempfile::TempDir, PerfilConexion) {
    let d = tempfile::tempdir().unwrap();
    let mut p = PerfilConexion::nuevo("regresiones", Motor::Sqlite);
    p.archivo = Some(d.path().join("tienda.db"));
    p.opciones.insert("crear".into(), "si".into());
    (d, p)
}

#[test]
fn sqlite_claves_que_no_se_reescriben() {
    let (_d, p) = sqlite();
    runtime().block_on(async {
        let mut s = conectar(&p, &None).await;
        let s = s.as_mut();
        bien(s, "CREATE TABLE citas (k DATETIME PRIMARY KEY, n TEXT)").await;
        bien(s, "INSERT INTO citas VALUES ('2026-01-01T10:00:00', 'A (con T)'), ('2026-01-01 10:00:00', 'B (con espacio)')").await;
        bien(s, "CREATE TABLE envios (id UUID PRIMARY KEY, n TEXT)").await;
        bien(
            s,
            "INSERT INTO envios VALUES ('6B1D3C1E-0000-4000-8000-000000000001', 'mayúsculas'), ('6b1d3c1e-0000-4000-8000-000000000001', 'minúsculas')",
        )
        .await;
        // Se borra la fila leída, no la que tiene la forma canónica.
        for (t, ordenar, quedan) in [("citas", "n", "B (con espacio)"), ("envios", "n", "minúsculas")] {
            let f = bien(s, &format!("SELECT * FROM {t} ORDER BY {ordenar}")).await;
            let clave = f.iter().find(|x| x[1] != Valor::Texto(quedan.into())).unwrap()[0].clone();
            let lote = LoteCambios {
                tabla: RefTabla::new(None, t),
                clave: vec![if t == "citas" { "k" } else { "id" }.into()],
                cambios: vec![CambioFila::Borrar { clave: vec![(if t == "citas" { "k" } else { "id" }.into(), clave)] }],
                comprobar_originales: true,
                devolver_filas: false,
            };
            s.aplicar(&lote).await.unwrap();
            let f = bien(s, &format!("SELECT n FROM {t}")).await;
            assert_eq!(f, vec![vec![Valor::Texto(quedan.into())]], "{t}");
        }
        // UUID guardado como BLOB en la clave: se edita por sus bytes.
        bien(s, "CREATE TABLE fichas (id UUID PRIMARY KEY, n TEXT)").await;
        bien(s, "INSERT INTO fichas VALUES (X'6B1D3C1E000040008000000000000001', 'x')").await;
        let id = bien(s, "SELECT id FROM fichas").await[0][0].clone();
        let lote = LoteCambios {
            tabla: RefTabla::new(None, "fichas"),
            clave: vec!["id".into()],
            cambios: vec![CambioFila::Actualizar {
                clave: vec![("id".into(), id)],
                cambios: vec![("n".into(), Valor::Texto("y".into()))],
                originales: vec![("n".into(), Valor::Texto("x".into()))],
            }],
            comprobar_originales: true,
            devolver_filas: false,
        };
        assert_eq!(s.aplicar(&lote).await.unwrap().actualizadas, 1);
    });
}

#[test]
fn sqlite_volcado_sin_cambiar_datos() {
    let (d, p) = sqlite();
    let (s, id, _esquema) = servicio(&p, &None, d.path());
    por_fachada(&s, id, Peticion::new("CREATE TABLE stock (id INTEGER PRIMARY KEY, activo BOOLEAN, alta DATE, dato REAL, cuando DATETIME)")).unwrap();
    por_fachada(&s, id, Peticion::new("INSERT INTO stock VALUES (1, 5, '05/01/2026', 1e999, '2026-01-01T10:00:00'), (2, 1, '2026-01-05', -1e999, NULL)"))
        .unwrap();
    let antes = por_fachada(&s, id, Peticion::new("SELECT id, activo, alta, typeof(dato), dato > 0, cuando FROM stock ORDER BY id")).unwrap();
    assert_eq!(antes[0][1], Valor::Entero(5), "BOOLEAN 5 no es «true»");
    let errores = volcar_y_restaurar(&s, id, vec![tabla("stock", Some("main".into()))], d.path().join("v.sql"));
    assert!(errores.is_empty(), "{errores:?}");
    let despues = por_fachada(&s, id, Peticion::new("SELECT id, activo, alta, typeof(dato), dato > 0, cuando FROM stock ORDER BY id")).unwrap();
    assert_eq!(antes, despues);
    assert_eq!(despues[0][3], Valor::Texto("real".into()), "±Inf no se convierte en NULL");
    s.apagar();
}

#[test]
fn sqlite_csv_y_binarios_de_ida_y_vuelta() {
    let (d, p) = sqlite();
    let (s, id, _esquema) = servicio(&p, &None, d.path());
    por_fachada(&s, id, Peticion::new("CREATE TABLE fotos (id INTEGER PRIMARY KEY, nota TEXT NOT NULL, img BLOB)")).unwrap();
    por_fachada(&s, id, Peticion::new("INSERT INTO fotos VALUES (1, '', X'CAFEBABE'), (2, 'NULL', X'00FF'), (3, 'x', NULL)")).unwrap();
    let objeto = tabla("fotos", Some("main".into()));
    for (formato, ext) in [(Formato::Csv, "csv"), (Formato::Json, "json")] {
        let archivo = d.path().join(format!("fotos.{ext}"));
        s.exportar(id, OrigenExportacion::Tabla(objeto.clone()), OpcionesExportacion::new(formato, dbcontroler_sql::Dialecto::Sqlite), archivo.clone(), None)
            .fin
            .esperar_bloqueando()
            .unwrap();
        let copia = format!("fotos_{ext}");
        por_fachada(&s, id, Peticion::new(format!("CREATE TABLE {copia} (id INTEGER PRIMARY KEY, nota TEXT NOT NULL, img BLOB)"))).unwrap();
        let mut csv = OpcionesCsv::default();
        csv.nulo = String::new();
        let inf = s
            .importar(
                id,
                PlanImportacion {
                    archivo,
                    opciones: OpcionesImportacion { formato, csv, hoja: None, saltar: 0, binario: Default::default() },
                    destino: RefTabla::new(Some("main"), &copia),
                    correspondencias: vec![("id".into(), Some(0)), ("nota".into(), Some(1)), ("img".into(), Some(2))],
                    crear: None,
                    vaciar: false,
                    filas_por_lote: 10,
                    al_fallar: AlFallarFila::Detener,
                },
            )
            .fin
            .esperar_bloqueando()
            .unwrap();
        assert_eq!(inf.insertadas, 3, "{ext}: {inf:?}");
        let a = por_fachada(&s, id, Peticion::new("SELECT id, nota, hex(img) FROM fotos ORDER BY id")).unwrap();
        let b = por_fachada(&s, id, Peticion::new(format!("SELECT id, nota, hex(img) FROM {copia} ORDER BY id"))).unwrap();
        assert_eq!(a, b, "{ext}");
    }
    s.apagar();
}

#[test]
fn sqlite_seguridad_del_filtro_y_del_plan() {
    let (d, mut p) = sqlite();
    p.entorno = Entorno::Produccion;
    let (s, id, _esquema) = servicio(&p, &None, d.path());
    por_fachada(&s, id, confirmada("CREATE TABLE t (a INTEGER); INSERT INTO t VALUES (1), (2)")).unwrap();
    let mut filtro = Peticion::new("SELECT * FROM t WHERE 1=1; DELETE FROM t WHERE a = 1");
    filtro.dividir = false;
    filtro.origen = OrigenPeticion::Datos;
    assert!(por_fachada(&s, id, filtro).is_err());
    assert!(s.plan(id, "SELECT 1; DELETE FROM t".into(), false, None).esperar_bloqueando().is_err());
    assert_eq!(por_fachada(&s, id, Peticion::new("SELECT count(*) FROM t")).unwrap()[0][0], Valor::Entero(2));
    s.apagar();
}

// ───────────────────────────── PostgreSQL ─────────────────────────────

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_tipos_que_no_hunden_la_sesion() {
    let Some((p, c)) = servidor(Motor::Postgres) else { return };
    let d = tempfile::tempdir().unwrap();
    let (s, id, _esquema) = servicio(&p, &c, d.path());
    let preparar = "DROP SCHEMA IF EXISTS reg_tipos CASCADE; CREATE SCHEMA reg_tipos; SET search_path TO reg_tipos;
        CREATE TYPE estado_pedido AS ENUM ('nuevo', 'enviado');
        CREATE TABLE estados (id int PRIMARY KEY, estado estado_pedido, plazo interval, ip inet, datos json, b tsvector, x xml);
        INSERT INTO estados VALUES (1, 'nuevo', '2 days', '10.0.0.1', '{\"b\":1,\"a\":2}', 'a b', '<a/>')";
    por_fachada(&s, id, confirmada(preparar)).unwrap();
    // Antes, cualquiera de estas hundía la sesión con un pánico de sqlx.
    for sql in ["SELECT * FROM estados", "SELECT 'a'::tsvector", "SELECT '<a/>'::xml", "SELECT txid_current_snapshot()", "SELECT pg_current_wal_lsn()"] {
        let f = por_fachada(&s, id, Peticion::new(sql)).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(f.len(), 1, "{sql}");
    }
    let f = por_fachada(&s, id, Peticion::new("SELECT estado, datos FROM estados")).unwrap();
    assert_eq!(f[0][0].mostrar(), "nuevo");
    // json conserva el orden de las claves.
    assert_eq!(f[0][1].mostrar(), "{\"b\":1,\"a\":2}");
    // Con parámetros (protocolo binario): ±infinity no hunde la sesión.
    let mut q = Peticion::new("SELECT 'infinity'::timestamp, '-infinity'::date, $1::int, '10.0.0.1/8'::inet, ARRAY['2026-01-01'::date], 0.1::float4");
    q.parametros = vec![Valor::Entero(1)];
    let f = por_fachada(&s, id, q).unwrap();
    assert_eq!(f[0][0].mostrar(), "infinity");
    assert_eq!(f[0][1].mostrar(), "-infinity");
    assert_eq!(f[0][3].mostrar(), "10.0.0.1/8");
    assert_eq!(f[0][4].mostrar(), "{2026-01-01}");
    assert_eq!(f[0][5], Valor::Real(0.1));
    assert!(por_fachada(&s, id, Peticion::new("SELECT 1")).is_ok(), "la sesión sigue viva");
    por_fachada(&s, id, confirmada("DROP SCHEMA reg_tipos CASCADE")).unwrap();
    s.apagar();
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_edicion_exacta() {
    let Some((p, c)) = servidor(Motor::Postgres) else { return };
    runtime().block_on(async {
        let mut s = conectar(&p, &c).await;
        let s = s.as_mut();
        bien(
            s,
            "DROP SCHEMA IF EXISTS reg_edicion CASCADE; CREATE SCHEMA reg_edicion; SET search_path TO reg_edicion;
             CREATE TYPE estado_pedido AS ENUM ('nuevo', 'enviado');
             CREATE TABLE paises (codigo char(5) PRIMARY KEY, nombre text, total numeric, etiquetas text[], plazo interval,
                                  estado estado_pedido, datos json, peso real);
             INSERT INTO paises VALUES ('ES', 'España', 1.5, ARRAY['a,b','c'], '1 day', 'nuevo', '{\"x\": 1}', 0.1)",
        )
        .await;
        let leer = "SELECT codigo, nombre, total, etiquetas, plazo, estado, datos, peso FROM paises";
        let f = bien(s, leer).await;
        let nombres = ["codigo", "nombre", "total", "etiquetas", "plazo", "estado", "datos", "peso"];
        let grande = "0.12345678901234567890123456789012345678901234567890";
        let lista = Valor::desde_texto(&f[0][3].mostrar(), dbcontroler_motor::TipoLogico::Lista).unwrap();
        let lote = LoteCambios {
            tabla: RefTabla::new(Some("reg_edicion"), "paises"),
            clave: vec!["codigo".into()],
            cambios: vec![CambioFila::Actualizar {
                clave: vec![("codigo".into(), f[0][0].clone())],
                cambios: vec![("total".into(), Valor::Decimal(grande.into())), ("etiquetas".into(), lista)],
                // Todos los originales, también los que no tienen «=» exacto.
                originales: nombres.iter().zip(&f[0]).skip(1).map(|(n, v)| (n.to_string(), v.clone())).collect(),
            }],
            comprobar_originales: true,
            devolver_filas: false,
        };
        assert_eq!(s.aplicar(&lote).await.unwrap().actualizadas, 1);
        let f = bien(s, "SELECT total::text, etiquetas::text FROM paises").await;
        assert_eq!(f[0][0], Valor::Texto(grande.into()));
        assert_eq!(f[0][1], Valor::Texto("{\"a,b\",c}".into()));
        bien(s, "DROP SCHEMA reg_edicion CASCADE").await;
    });
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_volcado_con_secuencias_y_matrices() {
    let Some((p, c)) = servidor(Motor::Postgres) else { return };
    let d = tempfile::tempdir().unwrap();
    let (s, id, _esquema) = servicio(&p, &c, d.path());
    por_fachada(
        &s,
        id,
        confirmada(
            "DROP TABLE IF EXISTS reg_pedidos; CREATE TABLE reg_pedidos (id serial PRIMARY KEY, fechas date[], vacia int[], uuids uuid[], n text);
             INSERT INTO reg_pedidos (fechas, vacia, uuids, n) VALUES (ARRAY['2026-01-01'::date], '{}', ARRAY['6b1d3c1e-0000-4000-8000-000000000001'::uuid], 'uno')",
        ),
    )
    .unwrap();
    let esquema = Some("public".to_string());
    let errores = volcar_y_restaurar(&s, id, vec![tabla("reg_pedidos", esquema)], d.path().join("v.sql"));
    assert!(errores.is_empty(), "{errores:?}");
    // La secuencia existe y sigue después de las claves volcadas.
    por_fachada(&s, id, Peticion::new("INSERT INTO reg_pedidos (n) VALUES ('dos')")).unwrap();
    let f = por_fachada(&s, id, Peticion::new("SELECT id, fechas::text, vacia::text FROM reg_pedidos ORDER BY id")).unwrap();
    assert_eq!(f.len(), 2);
    assert_eq!(f[1][0], Valor::Entero(2));
    assert_eq!(f[0][1], Valor::Texto("{2026-01-01}".into()));
    assert_eq!(f[0][2], Valor::Texto("{}".into()));
    por_fachada(&s, id, confirmada("DROP TABLE reg_pedidos")).unwrap();
    s.apagar();
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_restaurar_con_errores_en_transaccion() {
    let Some((p, c)) = servidor(Motor::Postgres) else { return };
    let d = tempfile::tempdir().unwrap();
    let (s, id, _esquema) = servicio(&p, &c, d.path());
    por_fachada(&s, id, confirmada("DROP TABLE IF EXISTS reg_lineas")).unwrap();
    let script = d.path().join("lineas.sql");
    std::fs::write(
        &script,
        "CREATE TABLE reg_lineas (id int PRIMARY KEY, n text);\nINSERT INTO reg_lineas VALUES (1, 'uno');\nINSERT INTO reg_lineas VALUES (1, 'duplicada');\nINSERT INTO reg_lineas VALUES (2, 'dos');\n",
    )
    .unwrap();
    let inf = s
        .restaurar(id, OpcionesRestauracion { origen: script, continuar_si_falla: true, transaccion: true, base: None })
        .fin
        .esperar_bloqueando()
        .unwrap();
    assert_eq!(inf.errores.len(), 1, "{:?}", inf.errores);
    let f = por_fachada(&s, id, Peticion::new("SELECT count(*) FROM reg_lineas")).unwrap();
    assert_eq!(f[0][0], Valor::Entero(2), "lo que no falló queda restaurado");
    por_fachada(&s, id, confirmada("DROP TABLE reg_lineas")).unwrap();
    s.apagar();
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_seguridad() {
    let Some((mut p, c)) = servidor(Motor::Postgres) else { return };
    let d = tempfile::tempdir().unwrap();
    p.entorno = Entorno::Produccion;
    let (s, id, _esquema) = servicio(&p, &c, d.path());
    por_fachada(&s, id, confirmada("DROP TABLE IF EXISTS reg_t; CREATE TABLE reg_t (a int); INSERT INTO reg_t VALUES (1), (2)")).unwrap();
    let mut filtro = Peticion::new("SELECT * FROM reg_t WHERE 1=1; DELETE FROM reg_t WHERE a = 1");
    filtro.dividir = false;
    filtro.origen = OrigenPeticion::Datos;
    assert!(por_fachada(&s, id, filtro).is_err());
    assert!(s.plan(id, "SELECT 1; DELETE FROM reg_t".into(), false, None).esperar_bloqueando().is_err());
    assert_eq!(por_fachada(&s, id, Peticion::new("SELECT count(*) FROM reg_t")).unwrap()[0][0], Valor::Entero(2));
    por_fachada(&s, id, confirmada("DROP TABLE reg_t")).unwrap();
    s.apagar();
    // Solo lectura: no se puede quitar la protección del servidor.
    let d = tempfile::tempdir().unwrap();
    let mut p = p.clone();
    p.id = uuid::Uuid::new_v4();
    p.solo_lectura = true;
    let (s, id, _esquema) = servicio(&p, &c, d.path());
    for sql in ["SET default_transaction_read_only = off", "SELECT set_config('default_transaction_read_only', 'off', false)", "BEGIN READ WRITE"] {
        assert!(matches!(s.ejecutar(id, Peticion::new(sql), Cupo::ilimitado()).fin.esperar_bloqueando(), Err(Error::SoloLectura(_))), "{sql}");
    }
    s.apagar();
}

// ───────────────────────────── MariaDB ─────────────────────────────

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mariadb_volcado_fiel() {
    let Some((mut p, c)) = servidor(Motor::MariaDb) else { return };
    // Zona de la sesión distinta de UTC: los TIMESTAMP no se desplazan.
    p.opciones.insert("time_zone".into(), "+01:00".into());
    let d = tempfile::tempdir().unwrap();
    let (s, id, base) = servicio(&p, &c, d.path());
    por_fachada(
        &s,
        id,
        confirmada(
            "DROP TABLE IF EXISTS medidas, `rows`;
             CREATE TABLE medidas (id INT PRIMARY KEY, alta TIMESTAMP NULL, activo TINYINT(1), ruta VARCHAR(50), zona POLYGON, peso FLOAT);
             INSERT INTO medidas VALUES (1, '2026-01-01 10:00:00', 5, 'C:\\\\ruta',
                ST_GeomFromText('POLYGON((0 0,10 0,10 10,0 10,0 0),(2 2,4 2,4 4,2 4,2 2))'), 0.1);
             CREATE TABLE `rows` (id INT PRIMARY KEY);
             INSERT INTO `rows` VALUES (1)",
        ),
    )
    .unwrap();
    let leer = "SELECT id, UNIX_TIMESTAMP(alta), activo, ruta, ST_AsText(zona), peso FROM medidas";
    let antes = por_fachada(&s, id, Peticion::new(leer)).unwrap();
    assert_eq!(antes[0][2], Valor::Entero(5), "TINYINT(1) = 5 no es «true»");
    let f = por_fachada(&s, id, Peticion::new("SELECT alta FROM medidas")).unwrap();
    assert_eq!(f[0][0].mostrar(), "2026-01-01 10:00:00", "la hora que da el servidor, sin zona inventada");
    let errores = volcar_y_restaurar(&s, id, vec![tabla("medidas", base.clone()), tabla("rows", base)], d.path().join("v.sql"));
    assert!(errores.is_empty(), "{errores:?}");
    let despues = por_fachada(&s, id, Peticion::new(leer)).unwrap();
    assert_eq!(antes, despues);
    // Edición con un FLOAT en los originales: no da «la fila ha cambiado».
    let f = por_fachada(&s, id, Peticion::new("SELECT id, peso FROM medidas")).unwrap();
    let lote = LoteCambios {
        tabla: RefTabla::new(None, "medidas"),
        clave: vec!["id".into()],
        cambios: vec![CambioFila::Actualizar {
            clave: vec![("id".into(), f[0][0].clone())],
            cambios: vec![("activo".into(), Valor::Entero(6))],
            originales: vec![("peso".into(), f[0][1].clone()), ("activo".into(), Valor::Entero(5))],
        }],
        comprobar_originales: true,
        devolver_filas: false,
    };
    assert_eq!(s.aplicar(id, lote, true).esperar_bloqueando().unwrap().actualizadas, 1);
    por_fachada(&s, id, confirmada("DROP TABLE medidas, `rows`")).unwrap();
    s.apagar();
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mariadb_zona_y_seguridad() {
    let Some((mut p, c)) = servidor(Motor::MariaDb) else { return };
    runtime().block_on(async {
        // Sin time_zone en el perfil, la sesión usa la del servidor.
        let mut s = conectar(&p, &c).await;
        let f = bien(s.as_mut(), "SELECT @@session.time_zone = @@global.time_zone").await;
        assert_eq!(f[0][0], Valor::Entero(1));
    });
    let d = tempfile::tempdir().unwrap();
    p.solo_lectura = true;
    p.entorno = Entorno::Produccion;
    let (s, id, _esquema) = servicio(&p, &c, d.path());
    for sql in ["SET PASSWORD = PASSWORD('nueva')", "SET GLOBAL max_connections = 10", "SET SESSION TRANSACTION READ WRITE"] {
        assert!(matches!(s.ejecutar(id, Peticion::new(sql), Cupo::ilimitado()).fin.esperar_bloqueando(), Err(Error::SoloLectura(_))), "{sql}");
    }
    assert!(por_fachada(&s, id, Peticion::new("SET NAMES utf8mb4")).is_ok());
    s.apagar();
}
