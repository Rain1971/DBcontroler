//! Objetos de otra base: dos bases (o dos esquemas) con una tabla del mismo
//! nombre. Lo que se hace sobre una nunca puede caer en la otra: datos,
//! edición de filas, metadatos, exportación, volcado, reconexión y la base
//! de cada petición.
//!
//! Contra servidores reales (`#[ignore]`), con las variables de
//! `tests/servidores.rs` (`DBC_TEST_MYSQL`, `DBC_TEST_PG`): la base de la URL
//! y una segunda base `prueba_otra` en la que el usuario puede escribir
//! (`scripts/servidores-prueba.sh` las crea).

use std::sync::Arc;

use dbcontroler_motor::edicion::{CambioFila, LoteCambios};
use dbcontroler_motor::ejecucion::{Cupo, EventoEjecucion, Peticion, ResumenEjecucion};
use dbcontroler_motor::fachada::{ConexionAbierta, ConfigServicio, Ejecucion, OrigenExportacion, Servicio};
use dbcontroler_motor::historial::FiltroHistorial;
use dbcontroler_motor::introspeccion::{Ambito, RefObjeto, TipoObjeto};
use dbcontroler_motor::perfil::{Autenticacion, PerfilConexion};
use dbcontroler_motor::rutas::Rutas;
use dbcontroler_motor::secretos::{LlaveroMemoria, Secreto, SecretosPerfil};
use dbcontroler_motor::transferencia::{Formato, OpcionesExportacion};
use dbcontroler_motor::volcado::{OpcionesRestauracion, OpcionesVolcado};
use dbcontroler_motor::{Motor, Valor};
use dbcontroler_sql::RefTabla;

const OTRA: &str = "prueba_otra";

fn perfil_de_url(url: &str, motor: Motor) -> (PerfilConexion, Option<Secreto>) {
    let (_, resto) = url.split_once("://").expect("URL sin esquema");
    let (credenciales, destino) = resto.rsplit_once('@').unwrap_or(("", resto));
    let (usuario, clave) = credenciales.split_once(':').unwrap_or((credenciales, ""));
    let (hostpuerto, base) = destino.split_once('/').unwrap_or((destino, ""));
    let (host, puerto) = hostpuerto.rsplit_once(':').map(|(h, p)| (h, p.parse().ok())).unwrap_or((hostpuerto, None));
    let mut p = PerfilConexion::nuevo("bases", motor);
    p.host = host.into();
    p.puerto = puerto;
    p.usuario = usuario.into();
    p.base = base.into();
    (p, (!clave.is_empty()).then(|| Secreto::new(clave)))
}

fn servidor(var: &str, motor: Motor) -> Option<(PerfilConexion, Option<Secreto>)> {
    match std::env::var(var).ok().filter(|v| !v.is_empty()) {
        Some(u) => Some(perfil_de_url(&u, motor)),
        None => {
            eprintln!("{var} no está definida: prueba omitida");
            None
        }
    }
}

struct Prueba {
    s: Servicio,
    cx: ConexionAbierta,
    _d: tempfile::TempDir,
}

fn abrir(p: PerfilConexion, c: Option<Secreto>) -> Prueba {
    let d = tempfile::tempdir().unwrap();
    let (s, _eventos) = Servicio::iniciar(ConfigServicio {
        rutas: Rutas::en(&d.path().join("perfil")),
        llavero: Arc::new(LlaveroMemoria::new()),
        hilos: 2,
        capacidad_eventos: 8,
        maximo_historial: 100,
    })
    .unwrap();
    let mut p = p;
    p.autenticacion = Autenticacion::Llavero;
    s.guardar_perfil(p.clone(), SecretosPerfil { base: c, ..Default::default() }).esperar_bloqueando().unwrap();
    let cx = s.abrir(p.id).esperar_bloqueando().unwrap();
    Prueba { s, cx, _d: d }
}

impl Prueba {
    /// Ejecuta en una base (`None` = donde esté la sesión).
    fn en(&self, base: Option<&str>, sql: &str) -> (Result<ResumenEjecucion, dbcontroler_motor::Error>, Vec<Vec<Valor>>) {
        let mut p = Peticion::new(sql);
        p.confirmada = true;
        p.base = base.map(str::to_string);
        recoger(self.s.ejecutar(self.cx.id, p, Cupo::ilimitado()))
    }

    /// Ejecuta en una base y exige que no haya errores.
    fn bien(&self, base: Option<&str>, sql: &str) -> (ResumenEjecucion, Vec<Vec<Valor>>) {
        let (r, f) = self.en(base, sql);
        let r = r.unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert!(r.sentencias.iter().all(|x| x.error.is_none()), "{sql}: {:?}", r.sentencias);
        (r, f)
    }

    fn texto(&self, base: Option<&str>, sql: &str) -> String {
        self.bien(base, sql).1[0][0].mostrar()
    }
}

fn recoger(e: Ejecucion) -> (Result<ResumenEjecucion, dbcontroler_motor::Error>, Vec<Vec<Valor>>) {
    let mut filas = Vec::new();
    while let Ok(x) = e.eventos.recv_blocking() {
        if let EventoEjecucion::Filas { filas: f, .. } = x {
            filas.extend(f.iter().map(|f| f.to_vec()));
        }
    }
    (e.fin.esperar_bloqueando(), filas)
}

fn lote_update(tabla: RefTabla, v: &str) -> LoteCambios {
    LoteCambios {
        tabla,
        clave: vec!["id".into()],
        cambios: vec![CambioFila::Actualizar { clave: vec![("id".into(), Valor::Entero(1))], cambios: vec![("v".into(), Valor::Texto(v.into()))], originales: vec![] }],
        comprobar_originales: false,
        devolver_filas: false,
    }
}

// ───────────────────────────── MariaDB / MySQL ─────────────────────────────

#[test]
#[ignore = "necesita DBC_TEST_MYSQL y la base prueba_otra"]
fn mysql_dos_bases_con_la_misma_tabla() {
    let Some((p, c)) = servidor("DBC_TEST_MYSQL", Motor::MariaDb) else { return };
    let base = p.base.clone();
    let t = abrir(p, c);
    let b = Some(base.as_str());
    let o = Some(OTRA);
    for (bb, v) in [(b, "principal"), (o, "otra")] {
        t.bien(bb, "DROP TABLE IF EXISTS bas_t");
        t.bien(bb, &format!("CREATE TABLE bas_t (id INT PRIMARY KEY, v VARCHAR(20)); INSERT INTO bas_t VALUES (1, '{v}')"));
    }
    // Cada petición se ejecuta en su base, aunque la anterior fuese en otra.
    assert_eq!(t.texto(o, "SELECT v FROM bas_t"), "otra");
    assert_eq!(t.texto(b, "SELECT v FROM bas_t"), "principal");
    let (r, _) = t.bien(o, "SELECT 1");
    assert_eq!(r.base.as_deref(), Some(OTRA));
    // Un USE de una «pestaña» cambia su base (la devuelve el resumen) y no la
    // de la siguiente petición, que pide la suya. Se detecta escrito de
    // cualquier forma.
    for usar in [format!("USE {OTRA}"), format!("USE`{OTRA}`"), format!("USE\n{OTRA}")] {
        let (r, _) = t.bien(b, &usar);
        assert_eq!(r.base.as_deref(), Some(OTRA), "{usar:?}");
        assert_eq!(t.texto(b, "SELECT v FROM bas_t"), "principal");
    }
    // Edición de filas de la tabla de otra base con la sesión en la base del
    // perfil: cambia la de esa base y no la homónima.
    t.bien(b, "SELECT 1");
    let r = t.s.aplicar(t.cx.id, lote_update(RefTabla::new(Some(OTRA), "bas_t"), "cambiada"), true).esperar_bloqueando().unwrap();
    assert_eq!(r.actualizadas, 1);
    assert_eq!(t.texto(None, &format!("SELECT v FROM {OTRA}.bas_t")), "cambiada");
    assert_eq!(t.texto(None, &format!("SELECT v FROM {base}.bas_t")), "principal");
    // Metadatos y catálogo de la otra base.
    let objeto = RefObjeto { base: None, esquema: Some(OTRA.into()), nombre: "bas_t".into(), tipo: TipoObjeto::Tabla };
    let det = t.s.detalle_tabla(t.cx.id, objeto.clone()).esperar_bloqueando().unwrap();
    assert_eq!(det.columnas.len(), 2);
    let cat = t.s.catalogo(t.cx.id, Ambito::Esquema { base: None, esquema: OTRA.into() }, false).esperar_bloqueando().unwrap();
    assert_eq!(cat.base.as_deref(), Some(OTRA));
    assert!(cat.tabla(None, "bas_t").is_some());
    assert_eq!(t.s.contar_filas(t.cx.id, objeto.clone()).0.esperar_bloqueando().unwrap(), 1);
    // Exportar la tabla de la otra base con la conexión en la del perfil.
    let csv = t._d.path().join("otra.csv");
    let n = t
        .s
        .exportar(t.cx.id, OrigenExportacion::Tabla(objeto.clone()), OpcionesExportacion::new(Formato::Csv, Motor::MariaDb.dialecto()), csv.clone(), b.map(str::to_string))
        .fin
        .esperar_bloqueando()
        .unwrap();
    assert_eq!(n, 1);
    assert!(std::fs::read_to_string(&csv).unwrap().contains("cambiada"));
    // Volcado: se leen los datos de la otra base y el archivo no la nombra
    // (se restaura en la base que se elija).
    let volcado = t._d.path().join("otra.sql");
    t.s.volcar(
        t.cx.id,
        OpcionesVolcado {
            objetos: vec![objeto.clone()],
            estructura: true,
            datos: true,
            borrar_antes: true,
            filas_por_insert: 10,
            transaccion: false,
            destino: volcado.clone(),
            base: None,
        },
    )
    .fin
    .esperar_bloqueando()
    .unwrap();
    let texto = std::fs::read_to_string(&volcado).unwrap();
    assert!(texto.contains("INSERT INTO bas_t (") && texto.contains("cambiada") && !texto.contains(OTRA), "{texto}");
    t.bien(o, "DROP TABLE bas_t");
    let inf = t
        .s
        .restaurar(t.cx.id, OpcionesRestauracion { origen: volcado, continuar_si_falla: false, transaccion: false, base: Some(OTRA.into()) })
        .fin
        .esperar_bloqueando()
        .unwrap();
    assert!(inf.errores.is_empty(), "{:?}", inf.errores);
    assert_eq!(t.texto(None, &format!("SELECT v FROM {OTRA}.bas_t")), "cambiada");
    assert_eq!(t.texto(None, &format!("SELECT v FROM {base}.bas_t")), "principal");
    // Reconectar vuelve a la base en la que estaba la sesión.
    t.bien(o, "SELECT 1");
    let info = t.s.reconectar(t.cx.id).esperar_bloqueando().unwrap();
    assert_eq!(info.esquema_actual.as_deref(), Some(OTRA));
    assert_eq!(t.texto(None, "SELECT DATABASE()"), OTRA);
    // El historial anota la base en la que se ejecutó cada consulta.
    let h = t.s.historial(FiltroHistorial { texto: Some("SELECT v FROM bas_t".into()), ..Default::default() }).esperar_bloqueando().unwrap();
    assert!(h.iter().any(|e| e.base.as_deref() == Some(OTRA)) && h.iter().any(|e| e.base.as_deref() == b), "{h:?}");
    // Una base que no existe: no se ejecuta en otra.
    assert!(t.en(Some("no_existe_esta_base"), "SELECT v FROM bas_t").0.is_err());
    for bb in [b, o] {
        t.bien(bb, "DROP TABLE bas_t");
    }
}

// ───────────────────────────── PostgreSQL ─────────────────────────────

#[test]
#[ignore = "necesita DBC_TEST_PG y la base prueba_otra"]
fn postgres_dos_bases_y_dos_esquemas() {
    let Some((p, c)) = servidor("DBC_TEST_PG", Motor::Postgres) else { return };
    let base = p.base.clone();
    let t = abrir(p, c);
    let b = Some(base.as_str());
    let o = Some(OTRA);
    // La tabla de la otra base tiene una columna más, para distinguirlas.
    t.bien(b, "DROP TABLE IF EXISTS bas_t; CREATE TABLE bas_t (id int PRIMARY KEY, v text); INSERT INTO bas_t VALUES (1, 'principal')");
    t.bien(o, "DROP TABLE IF EXISTS bas_t; CREATE TABLE bas_t (id int PRIMARY KEY, v text, extra int); INSERT INTO bas_t VALUES (1, 'otra', 0)");
    assert_eq!(t.texto(o, "SELECT v FROM bas_t"), "otra");
    assert_eq!(t.texto(b, "SELECT v FROM bas_t"), "principal");
    let (r, _) = t.bien(o, "SELECT 1");
    assert_eq!(r.base.as_deref(), Some(OTRA));
    // Metadatos: desplegar la otra base en el árbol no deja la sesión de
    // metadatos «en ella» para lo siguiente.
    let objetos = t.s.objetos(t.cx.id, Ambito::Base(OTRA.into()), vec![TipoObjeto::Tabla]).esperar_bloqueando().unwrap();
    let de_la_otra = objetos.iter().find(|x| x.objeto.nombre == "bas_t").expect("bas_t en la otra base").objeto.clone();
    assert_eq!(de_la_otra.base.as_deref(), Some(OTRA));
    let principal = RefObjeto { base: b.map(str::to_string), esquema: Some("public".into()), nombre: "bas_t".into(), tipo: TipoObjeto::Tabla };
    let det = t.s.detalle_tabla(t.cx.id, principal.clone()).esperar_bloqueando().unwrap();
    assert_eq!(det.columnas.len(), 2, "columnas de la otra base: {:?}", det.columnas.iter().map(|c| &c.nombre).collect::<Vec<_>>());
    assert_eq!(det.resumen.objeto.base.as_deref(), b);
    let cat = t.s.catalogo(t.cx.id, Ambito::Servidor, false).esperar_bloqueando().unwrap();
    assert_eq!(cat.base.as_deref(), b);
    assert_eq!(cat.tabla(Some("public"), "bas_t").map(|x| x.columnas.len()), Some(2));
    assert!(!cat.ruta_busqueda.is_empty());
    let det = t.s.detalle_tabla(t.cx.id, de_la_otra.clone()).esperar_bloqueando().unwrap();
    assert_eq!(det.columnas.len(), 3);
    let ddl = t.s.ddl(t.cx.id, principal.clone()).esperar_bloqueando().unwrap();
    assert!(!ddl.contains("extra"), "{ddl}");
    assert_eq!(t.s.contar_filas(t.cx.id, de_la_otra.clone()).0.esperar_bloqueando().unwrap(), 1);
    // Edición de filas de la otra base con la sesión en la del perfil.
    t.bien(b, "SELECT 1");
    let r = t.s.aplicar(t.cx.id, lote_update(RefTabla::en_base(o, Some("public"), "bas_t"), "cambiada"), true).esperar_bloqueando().unwrap();
    assert_eq!(r.actualizadas, 1);
    assert_eq!(t.texto(o, "SELECT v FROM bas_t"), "cambiada");
    assert_eq!(t.texto(b, "SELECT v FROM bas_t"), "principal");
    // Exportar la tabla de la otra base.
    let csv = t._d.path().join("otra.csv");
    let n = t
        .s
        .exportar(t.cx.id, OrigenExportacion::Tabla(de_la_otra.clone()), OpcionesExportacion::new(Formato::Csv, Motor::Postgres.dialecto()), csv.clone(), b.map(str::to_string))
        .fin
        .esperar_bloqueando()
        .unwrap();
    assert_eq!(n, 1);
    assert!(std::fs::read_to_string(&csv).unwrap().contains("cambiada"));
    // Con una transacción abierta no se cambia de base (se perdería).
    t.s.empezar(t.cx.id, None).esperar_bloqueando().unwrap();
    assert!(t.en(o, "SELECT 1").0.is_err());
    t.s.deshacer(t.cx.id).esperar_bloqueando().unwrap();
    // Reconectar vuelve a la base en la que estaba la sesión.
    t.bien(o, "SELECT 1");
    let info = t.s.reconectar(t.cx.id).esperar_bloqueando().unwrap();
    assert_eq!(info.base_actual.as_deref(), Some(OTRA));
    assert_eq!(t.texto(None, "SELECT current_database()"), OTRA);

    // Dos esquemas de la misma base con una tabla del mismo nombre.
    t.bien(b, "DROP SCHEMA IF EXISTS bas_a CASCADE; DROP SCHEMA IF EXISTS bas_b CASCADE; CREATE SCHEMA bas_a; CREATE SCHEMA bas_b");
    t.bien(b, "CREATE TABLE bas_a.t (id int PRIMARY KEY, v text); CREATE TABLE bas_b.t (id int PRIMARY KEY, v text)");
    t.bien(b, "INSERT INTO bas_a.t VALUES (1, 'a'); INSERT INTO bas_b.t VALUES (1, 'b')");
    let r = t.s.aplicar(t.cx.id, lote_update(RefTabla::en_base(b, Some("bas_b"), "t"), "b2"), true).esperar_bloqueando().unwrap();
    assert_eq!(r.actualizadas, 1);
    assert_eq!(t.texto(b, "SELECT v FROM bas_a.t"), "a");
    assert_eq!(t.texto(b, "SELECT v FROM bas_b.t"), "b2");
    let volcado = t._d.path().join("esquemas.sql");
    let objetos: Vec<RefObjeto> = ["bas_a", "bas_b"]
        .iter()
        .map(|e| RefObjeto { base: b.map(str::to_string), esquema: Some(e.to_string()), nombre: "t".into(), tipo: TipoObjeto::Tabla })
        .collect();
    t.s.volcar(
        t.cx.id,
        OpcionesVolcado { objetos, estructura: false, datos: true, borrar_antes: false, filas_por_insert: 10, transaccion: false, destino: volcado.clone(), base: None },
    )
    .fin
    .esperar_bloqueando()
    .unwrap();
    let texto = std::fs::read_to_string(&volcado).unwrap();
    assert!(texto.contains("INSERT INTO bas_a.t") && texto.contains("INSERT INTO bas_b.t") && texto.contains("'b2'"), "{texto}");
    t.bien(b, "DROP SCHEMA bas_a CASCADE; DROP SCHEMA bas_b CASCADE; DROP TABLE bas_t");
    t.bien(o, "DROP TABLE bas_t");
}
