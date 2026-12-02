//! Usuarios y permisos contra un servidor real, de ida y vuelta.
//!
//! Sigue el mismo camino que la pantalla de usuarios de la interfaz
//! (`dbcontroler-gui/src/pantallas/usuarios.rs`):
//!
//! 1. `consultas_cuentas` → ejecutar una a una (las opcionales pueden
//!    fallar) → `cuentas_desde`;
//! 2. `consultas_permisos` → `permisos_desde` para la cuenta elegida;
//! 3. se edita una copia del `DetalleCuenta`, `diferencias_en` (o
//!    `cambios_crear` para una cuenta nueva) da los cambios y
//!    `sql_cambios` el guion, que se ejecuta entero en una petición;
//! 4. se vuelve a leer y se compara con lo pedido (como `sin_aplicar` de la
//!    interfaz, con la delegación ajustada por `ajustar_delegacion`), además
//!    de comprobar a mano lo que la interfaz enseñaría.
//!
//! Marcada `#[ignore]`: se lanza con
//!
//! ```text
//! source scripts/servidores-prueba.sh arrancar
//! cargo test --release -p dbcontroler-motor --test usuarios -- --ignored --test-threads=1
//! ```
//!
//! Hace falta una cuenta que pueda crear usuarios y dar cualquier permiso
//! (`ALL PRIVILEGES ON *.* WITH GRANT OPTION`): `DBC_TEST_MYSQL_ADMIN` si
//! está definida y, si no, `DBC_TEST_MYSQL`. El dialecto es el que detecta
//! la conexión (`InfoServidor::motor`), como hace la interfaz.
//!
//! Todas las cuentas y objetos que crea empiezan por `dbc_prueba_` y se
//! borran al empezar. Los fallos no paran la prueba: se apuntan y al final
//! se enseñan todos juntos con el SQL generado y el error o lo leído.

use std::fmt::Debug;

use dbcontroler_motor::controlador::{DestinoConexion, Sesion};
use dbcontroler_motor::ejecucion::{Control, Cupo, EventoEjecucion, OrigenPeticion, Peticion};
use dbcontroler_motor::perfil::PerfilConexion;
use dbcontroler_motor::secretos::Secreto;
use dbcontroler_motor::{Motor, motores};
use dbcontroler_sql::Dialecto;
use dbcontroler_sql::usuarios::{
    self, AmbitoPermiso, Atributo, Cambio, Conjunto, Cuenta, DetalleCuenta, EstadoPermiso, Permiso, TipoCuenta, TipoObjetoPermiso,
};

// ───────────────────────────── Conexión ─────────────────────────────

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

fn url_admin() -> Option<String> {
    for v in ["DBC_TEST_MYSQL_ADMIN", "DBC_TEST_MYSQL"] {
        if let Some(u) = std::env::var(v).ok().filter(|u| !u.is_empty()) {
            return Some(u);
        }
    }
    eprintln!("DBC_TEST_MYSQL no está definida: prueba omitida");
    None
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap()
}

async fn conectar(p: &PerfilConexion, c: &Option<Secreto>) -> Result<Box<dyn Sesion>, String> {
    dbcontroler_motor::iniciar();
    motores::controlador(p.motor).conectar(&DestinoConexion::directo(p.clone(), c.clone())).await.map_err(|e| e.to_string())
}

/// ¿Puede entrar `usuario` con `clave` (por 127.0.0.1)?
async fn puede_entrar(admin: &PerfilConexion, usuario: &str, clave: &str) -> Result<(), String> {
    let mut p = admin.clone();
    p.usuario = usuario.into();
    let s = conectar(&p, &Some(Secreto::new(clave))).await?;
    let _ = s.cerrar().await;
    Ok(())
}

// ───────────────────────────── Ejecución ─────────────────────────────

/// Resultado de ejecutar un guion: conjuntos (columnas y filas como las
/// pasa la interfaz a `Conjunto`) y errores de las sentencias.
#[derive(Default)]
struct Salida {
    conjuntos: Vec<Conjunto>,
    errores: Vec<String>,
}

/// Ejecuta como `pantallas::ejecutar_interno`: petición interna,
/// confirmada, dividida en sentencias y parando en el primer error.
async fn ejecutar(s: &mut dyn Sesion, sql: &str) -> Salida {
    let mut p = Peticion::new(sql);
    p.origen = OrigenPeticion::Interna;
    p.confirmada = true;
    let (tx, rx) = async_channel::bounded(4096);
    let r = s.ejecutar(&p, &tx, &Control::new(Cupo::ilimitado())).await;
    drop(tx);
    let mut out = Salida::default();
    while let Ok(e) = rx.recv().await {
        match e {
            EventoEjecucion::Columnas { columnas, .. } => {
                out.conjuntos.push(Conjunto { columnas: columnas.iter().map(|c| c.nombre.clone()).collect(), filas: Vec::new() })
            }
            EventoEjecucion::Filas { filas, .. } => {
                if let Some(u) = out.conjuntos.last_mut() {
                    u.filas.extend(filas.iter().map(|f| f.iter().map(|v| if v.es_nulo() { None } else { Some(v.mostrar()) }).collect::<Vec<_>>()));
                }
            }
            _ => {}
        }
    }
    match r {
        Ok(r) => out.errores.extend(r.sentencias.iter().filter_map(|x| x.error.as_ref()).map(|e| format!("{e:?}"))),
        Err(e) => out.errores.push(e.to_string()),
    }
    out
}

async fn bien(s: &mut dyn Sesion, sql: &str) -> Vec<Conjunto> {
    let r = ejecutar(s, sql).await;
    assert!(r.errores.is_empty(), "{sql}: {:?}", r.errores);
    r.conjuntos
}

/// Como `leer` de la interfaz: una a una; una opcional que falla da `None`.
async fn leer(s: &mut dyn Sesion, consultas: &[usuarios::ConsultaLectura]) -> Result<Vec<Option<Conjunto>>, String> {
    let mut v = Vec::new();
    for q in consultas {
        let r = ejecutar(s, &q.sql).await;
        if r.errores.is_empty() {
            v.push(Some(r.conjuntos.into_iter().next().unwrap_or_default()));
        } else if q.opcional {
            v.push(None);
        } else {
            return Err(format!("{}: {:?}", q.sql, r.errores));
        }
    }
    Ok(v)
}

// ───────────────────────────── Pantalla simulada ─────────────────────────────

/// Lo que hace falta para leer y aplicar como la interfaz, y los fallos
/// apuntados.
struct Pantalla {
    s: Box<dyn Sesion>,
    d: Dialecto,
    fallos: Vec<String>,
}

impl Pantalla {
    fn fallo(&mut self, paso: &str, texto: String) {
        eprintln!("FALLO [{paso}] {texto}");
        self.fallos.push(format!("[{paso}] {texto}"));
    }

    fn comprobar<T: PartialEq + Debug>(&mut self, paso: &str, que: &str, esperado: T, leido: T) {
        if esperado != leido {
            self.fallo(paso, format!("{que}: se esperaba {esperado:?}, se leyó {leido:?}"));
        }
    }

    async fn cuentas(&mut self) -> Vec<Cuenta> {
        let q = usuarios::consultas_cuentas(self.d, Some("prueba")).expect("consultas_cuentas");
        let c = leer(&mut *self.s, &q).await.expect("leer cuentas");
        usuarios::cuentas_desde(self.d, &c)
    }

    /// Cuenta (por nombre y host) con sus permisos, como la enseña el
    /// editor; `None` si no está en la lista.
    async fn detalle(&mut self, nombre: &str, host: Option<&str>) -> Option<DetalleCuenta> {
        let buscada = Cuenta { nombre: nombre.into(), host: host.map(str::to_string), ..Default::default() };
        let cuenta = self.cuentas().await.into_iter().find(|c| c.misma(&buscada))?;
        let q = usuarios::consultas_permisos(self.d, &cuenta, Some("prueba")).expect("consultas_permisos");
        let conjuntos = match leer(&mut *self.s, &q).await {
            Ok(c) => c,
            Err(e) => {
                self.fallo(&format!("leer permisos de {nombre}"), e);
                return Some(DetalleCuenta { cuenta, permisos: vec![] });
            }
        };
        let permisos = usuarios::permisos_desde(self.d, &cuenta, Some("prueba"), &conjuntos);
        Some(DetalleCuenta { cuenta, permisos })
    }

    /// Ejecuta los cambios como el botón «Aplicar»: un solo guion.
    async fn aplicar(&mut self, paso: &str, cambios: &[Cambio]) -> Option<String> {
        let sql = match usuarios::sql_cambios(self.d, cambios) {
            Ok(s) => s,
            Err(e) => {
                self.fallo(paso, format!("sql_cambios dio error: {e} (cambios {cambios:?})"));
                return None;
            }
        };
        eprintln!("── {paso}\n{sql}");
        let r = ejecutar(&mut *self.s, &sql).await;
        if !r.errores.is_empty() {
            // Como la interfaz, si el guion cambió el modo, se deja como estaba.
            if sql.starts_with("SET @dbc_modo") {
                let _ = ejecutar(&mut *self.s, "SET SESSION sql_mode = @dbc_modo").await;
            }
            self.fallo(paso, format!("el servidor rechazó el guion\n{sql}error: {:?}", r.errores));
            return None;
        }
        Some(sql)
    }

    /// Edita como el editor: `antes` es lo leído, `editar` cambia la copia,
    /// se aplica y se vuelve a leer. Devuelve lo leído tras aplicar.
    async fn editar(&mut self, paso: &str, antes: &DetalleCuenta, clave: Option<&str>, editar: impl FnOnce(&mut DetalleCuenta)) -> Option<DetalleCuenta> {
        let mut despues = antes.clone();
        editar(&mut despues);
        let cambios = usuarios::diferencias_en(self.d, antes, &despues, clave);
        if cambios.is_empty() {
            self.fallo(paso, "diferencias_en no dio ningún cambio".into());
            return None;
        }
        let sql = self.aplicar(paso, &cambios).await?;
        let mut esperado = despues.clone();
        usuarios::ajustar_delegacion(self.d, antes, &mut esperado);
        self.releer(paso, &esperado, &sql).await
    }

    /// Crea como «Nuevo usuario» / «Nuevo rol».
    async fn crear(&mut self, paso: &str, nueva: &DetalleCuenta, clave: Option<&str>) -> Option<DetalleCuenta> {
        let cambios = usuarios::cambios_crear(nueva, clave);
        let sql = self.aplicar(paso, &cambios).await?;
        self.releer(paso, nueva, &sql).await
    }

    /// Vuelve a leer la cuenta pedida y la compara como `sin_aplicar`.
    async fn releer(&mut self, paso: &str, esperado: &DetalleCuenta, sql: &str) -> Option<DetalleCuenta> {
        let Some(leido) = self.detalle(&esperado.cuenta.nombre, esperado.cuenta.host.as_deref()).await else {
            self.fallo(paso, format!("tras aplicar, la cuenta {} no aparece en la lista\n{sql}", usuarios::id_cuenta(&esperado.cuenta)));
            return None;
        };
        let mut e = esperado.clone();
        e.cuenta.caduca = leido.cuenta.caduca.clone();
        e.cuenta.autenticacion = leido.cuenta.autenticacion.clone();
        e.cuenta.de_sistema = leido.cuenta.de_sistema;
        // Lo que `sin_aplicar` no compara: se compara aparte donde importa.
        e.cuenta.poner(Atributo::ClaveCaducada, leido.cuenta.tiene(Atributo::ClaveCaducada));
        let faltan: Vec<String> = usuarios::diferencias(&leido, &e, None).iter().map(Cambio::texto).collect();
        if !faltan.is_empty() {
            self.fallo(
                paso,
                format!(
                    "tras aplicar sin error, al volver a leer falta: {faltan:?}\n{sql}leído: {:?}\npermisos leídos: {:#?}",
                    leido.cuenta, leido.permisos
                ),
            );
        }
        Some(leido)
    }
}

// ───────────────────────────── Ayudas ─────────────────────────────

const BASE_TRABAJO: &str = "prueba";
/// Base con `_` en el nombre (la crea `servidores-prueba.sh`).
const BASE_CON_GUION: &str = "prueba_otra";
const TABLA: &str = "dbc_prueba_t";
const PROC: &str = "dbc_prueba_p";
const FUNC: &str = "dbc_prueba_f";

fn permiso(p: &str, ambito: &AmbitoPermiso, e: EstadoPermiso) -> Permiso {
    Permiso { privilegio: p.into(), ambito: ambito.clone(), estado: e, columnas: vec![] }
}

fn de_columnas(p: &str, ambito: &AmbitoPermiso, columnas: &[&str]) -> Permiso {
    Permiso { privilegio: p.into(), ambito: ambito.clone(), estado: EstadoPermiso::Concedido, columnas: columnas.iter().map(|c| c.to_string()).collect() }
}

fn objeto(base: &str, nombre: &str, tipo: TipoObjetoPermiso) -> AmbitoPermiso {
    AmbitoPermiso::Objeto { base: Some(base.into()), esquema: None, nombre: nombre.into(), tipo }
}

/// Privilegios (ordenados) con su estado sobre un ámbito, sin columnas.
fn en(d: &DetalleCuenta, ambito: &AmbitoPermiso) -> Vec<(String, EstadoPermiso)> {
    let mut v: Vec<(String, EstadoPermiso)> =
        d.permisos.iter().filter(|p| p.ambito == *ambito && p.columnas.is_empty()).map(|p| (p.privilegio.clone(), p.estado)).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

fn pares(v: &[(&str, EstadoPermiso)]) -> Vec<(String, EstadoPermiso)> {
    let mut v: Vec<(String, EstadoPermiso)> = v.iter().map(|(p, e)| (p.to_string(), *e)).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// Permisos por columnas sobre un ámbito: (privilegio, columnas ordenadas).
fn columnas_en(d: &DetalleCuenta, ambito: &AmbitoPermiso) -> Vec<(String, Vec<String>)> {
    let mut v: Vec<(String, Vec<String>)> = d
        .permisos
        .iter()
        .filter(|p| p.ambito == *ambito && !p.columnas.is_empty())
        .map(|p| {
            let mut c = p.columnas.clone();
            c.sort();
            (p.privilegio.clone(), c)
        })
        .collect();
    v.sort();
    v
}

/// Borra lo que haya quedado de otra pasada.
async fn limpiar(s: &mut dyn Sesion) {
    let r = bien(s, "SELECT User, Host, is_role FROM mysql.user WHERE User LIKE 'dbc\\_prueba\\_%'").await;
    for f in r.into_iter().flat_map(|c| c.filas) {
        let (n, h, rol) = (f[0].clone().unwrap_or_default(), f[1].clone().unwrap_or_default(), f[2].as_deref() == Some("Y"));
        let sql = if rol { format!("DROP ROLE IF EXISTS `{n}`") } else { format!("DROP USER IF EXISTS `{n}`@`{h}`") };
        bien(s, &sql).await;
    }
}

// ───────────────────────────── Prueba ─────────────────────────────

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mariadb_usuarios_ida_y_vuelta() {
    let Some(url) = url_admin() else { return };
    runtime().block_on(async move {
        let (perfil, clave_admin) = perfil_de_url(&url, Motor::MySql);
        let mut s = conectar(&perfil, &clave_admin).await.expect("conectar");
        let info = s.info().await.expect("info");
        // Como la interfaz tras el arreglo: el motor detectado, no el del perfil.
        let d = info.motor.dialecto();
        eprintln!("servidor {} → dialecto {d:?}", info.version_texto);
        if d != Dialecto::MariaDb {
            eprintln!("no es MariaDB: esta prueba cubre MariaDB");
            return;
        }
        limpiar(&mut *s).await;
        bien(
            &mut *s,
            &format!(
                "CREATE TABLE IF NOT EXISTS {BASE_TRABAJO}.{TABLA} (a INT, b INT);\n\
                 CREATE OR REPLACE PROCEDURE {BASE_TRABAJO}.{PROC}() SELECT 1;\n\
                 CREATE OR REPLACE FUNCTION {BASE_TRABAJO}.{FUNC}() RETURNS INT DETERMINISTIC RETURN 1"
            ),
        )
        .await;
        let mut p = Pantalla { s, d, fallos: Vec::new() };

        let servidor = AmbitoPermiso::Servidor;
        let base_guion = AmbitoPermiso::Base(usuarios::base_para_permiso(d, BASE_CON_GUION));
        let base = AmbitoPermiso::Base(usuarios::base_para_permiso(d, BASE_TRABAJO));
        let tabla = objeto(BASE_TRABAJO, TABLA, TipoObjetoPermiso::Tabla);
        let proc_ = objeto(BASE_TRABAJO, PROC, TipoObjetoPermiso::Procedimiento);
        let func = objeto(BASE_TRABAJO, FUNC, TipoObjetoPermiso::Rutina);
        use EstadoPermiso::{ConDelegacion as D, Concedido as C};

        // ── 1. Crear un usuario con contraseña, equipo y límite ──
        let clave1 = "Clave'1\\x";
        let u = "dbc_prueba_u1";
        let nueva = DetalleCuenta {
            cuenta: Cuenta { nombre: u.into(), host: Some("127.0.0.1".into()), limite_conexiones: Some(3), ..Default::default() },
            permisos: vec![permiso("SELECT", &base, C)],
        };
        let Some(mut cu) = p.crear("crear usuario", &nueva, Some(clave1)).await else {
            panic!("no se pudo crear el usuario: {:#?}", p.fallos);
        };
        p.comprobar("crear usuario", "tipo", TipoCuenta::Usuario, cu.cuenta.tipo);
        p.comprobar("crear usuario", "límite", Some(3), cu.cuenta.limite_conexiones);
        p.comprobar("crear usuario", "atributos", Vec::<Atributo>::new(), cu.cuenta.atributos.clone());
        p.comprobar("crear usuario", "permisos de la base", pares(&[("SELECT", C)]), en(&cu, &base));
        if let Err(e) = puede_entrar(&perfil, u, clave1).await {
            p.fallo("crear usuario", format!("no entra con la contraseña puesta: {e}"));
        }

        // ── 2. Crear un rol con un permiso de servidor y otro de base ──
        let r = "dbc_prueba_rol";
        let nuevo_rol = DetalleCuenta {
            cuenta: Cuenta { nombre: r.into(), host: None, tipo: TipoCuenta::Rol, ..Default::default() },
            permisos: vec![permiso("PROCESS", &servidor, C), permiso("SELECT", &base_guion, C)],
        };
        let mut rol = p.crear("crear rol", &nuevo_rol, None).await;
        if let Some(x) = &rol {
            p.comprobar("crear rol", "tipo", TipoCuenta::Rol, x.cuenta.tipo);
            p.comprobar("crear rol", "host", None, x.cuenta.host.clone());
            p.comprobar("crear rol", "permisos de servidor", pares(&[("PROCESS", C)]), en(x, &servidor));
            p.comprobar("crear rol", "permisos de la base con _", pares(&[("SELECT", C)]), en(x, &base_guion));
        }
        // Un segundo rol, para la pertenencia de un rol a otro.
        let r2 = "dbc_prueba_rol2";
        let rol2 = p
            .crear("crear rol 2", &DetalleCuenta { cuenta: Cuenta { nombre: r2.into(), tipo: TipoCuenta::Rol, ..Default::default() }, permisos: vec![] }, None)
            .await;
        // MariaDB no renombra roles: la biblioteca lo dice antes de ejecutar.
        if let Some(x) = &rol2 {
            let mut despues = x.clone();
            despues.cuenta.nombre = "dbc_prueba_rol3".into();
            if usuarios::sql_cambios(d, &usuarios::diferencias_en(d, x, &despues, None)).is_ok() {
                p.fallo("renombrar rol", "se esperaba un error (MariaDB no renombra roles)".into());
            }
        }

        // ── 2b. Usuario nuevo como lo deja la interfaz (equipo %), con
        // comilla en el nombre, creado bloqueado y con la contraseña caducada,
        // con permisos de base y de rol ──
        let uq = "dbc_prueba_o'neil";
        let nueva_q = DetalleCuenta {
            cuenta: Cuenta {
                nombre: uq.into(),
                host: Some("%".into()),
                atributos: vec![Atributo::Bloqueada, Atributo::ClaveCaducada],
                miembro_de: vec![r2.into()],
                ..Default::default()
            },
            permisos: vec![permiso("SELECT", &base_guion, D), permiso("INSERT", &base_guion, D), permiso("SELECT", &tabla, C)],
        };
        if let Some(x) = p.crear("crear usuario con comilla", &nueva_q, Some("x")).await {
            p.comprobar("crear usuario con comilla", "bloqueada", true, x.cuenta.tiene(Atributo::Bloqueada));
            p.comprobar("crear usuario con comilla", "caducada", true, x.cuenta.tiene(Atributo::ClaveCaducada));
            p.comprobar("crear usuario con comilla", "miembro de", vec![r2.to_string()], x.cuenta.miembro_de.clone());
            p.comprobar("crear usuario con comilla", "base con _", pares(&[("INSERT", D), ("SELECT", D)]), en(&x, &base_guion));
            p.comprobar("crear usuario con comilla", "tabla", pares(&[("SELECT", C)]), en(&x, &tabla));
            // Quitar un permiso y la delegación a la vez.
            if let Some(y) = p
                .editar("editar usuario con comilla", &x, None, |e| {
                    e.permisos.retain(|q| q.privilegio != "INSERT");
                    e.permisos.iter_mut().for_each(|q| q.estado = C);
                    e.cuenta.nombre = "dbc_prueba_o'neil2".into();
                })
                .await
            {
                p.comprobar("editar usuario con comilla", "base con _", pares(&[("SELECT", C)]), en(&y, &base_guion));
                let _ = p.aplicar("borrar usuario con comilla", &[Cambio::Borrar(y.cuenta.clone())]).await;
            }
        }

        // ── 3. Cambiar la contraseña ──
        let clave2 = "Otra-clave-2";
        if let Some(x) = p.editar("cambiar contraseña", &cu, Some(clave2), |_| {}).await {
            cu = x;
            if let Err(e) = puede_entrar(&perfil, u, clave2).await {
                p.fallo("cambiar contraseña", format!("no entra con la contraseña nueva: {e}"));
            }
            if puede_entrar(&perfil, u, clave1).await.is_ok() {
                p.fallo("cambiar contraseña", "sigue entrando con la contraseña vieja".into());
            }
        }

        // ── 4. Bloquear y desbloquear ──
        if let Some(x) = p.editar("bloquear", &cu, None, |e| e.cuenta.poner(Atributo::Bloqueada, true)).await {
            cu = x;
            p.comprobar("bloquear", "bloqueada", true, cu.cuenta.tiene(Atributo::Bloqueada));
            if puede_entrar(&perfil, u, clave2).await.is_ok() {
                p.fallo("bloquear", "una cuenta bloqueada sigue entrando".into());
            }
        }
        if let Some(x) = p.editar("desbloquear", &cu, None, |e| e.cuenta.poner(Atributo::Bloqueada, false)).await {
            cu = x;
            p.comprobar("desbloquear", "bloqueada", false, cu.cuenta.tiene(Atributo::Bloqueada));
            if let Err(e) = puede_entrar(&perfil, u, clave2).await {
                p.fallo("desbloquear", format!("desbloqueada no entra: {e}"));
            }
        }

        // ── 5. Contraseña caducada ──
        if let Some(x) = p.editar("caducar contraseña", &cu, None, |e| e.cuenta.poner(Atributo::ClaveCaducada, true)).await {
            cu = x;
            p.comprobar("caducar contraseña", "caducada", true, cu.cuenta.tiene(Atributo::ClaveCaducada));
        }
        // Desmarcar sin contraseña nueva: la biblioteca lo rechaza con un
        // mensaje (en los dos motores solo la quita una contraseña nueva).
        {
            let mut despues = cu.clone();
            despues.cuenta.poner(Atributo::ClaveCaducada, false);
            let cambios = usuarios::diferencias_en(d, &cu, &despues, None);
            if usuarios::sql_cambios(d, &cambios).is_ok() {
                p.fallo("descaducar sin contraseña", "se esperaba un error explicando que hace falta una contraseña nueva".into());
            }
        }
        // Con contraseña nueva y la casilla desmarcada: deja de estar caducada.
        let clave3 = "Tercera-3";
        if let Some(x) = p.editar("descaducar con contraseña nueva", &cu, Some(clave3), |e| e.cuenta.poner(Atributo::ClaveCaducada, false)).await {
            cu = x;
            p.comprobar("descaducar con contraseña nueva", "caducada", false, cu.cuenta.tiene(Atributo::ClaveCaducada));
            if let Err(e) = puede_entrar(&perfil, u, clave3).await {
                p.fallo("descaducar con contraseña nueva", format!("no entra: {e}"));
            }
        }
        // Contraseña nueva dejando la casilla marcada: queda caducada.
        if let Some(x) = p.editar("contraseña nueva ya caducada", &cu, Some(clave3), |e| e.cuenta.poner(Atributo::ClaveCaducada, true)).await {
            cu = x;
            p.comprobar("contraseña nueva ya caducada", "caducada", true, cu.cuenta.tiene(Atributo::ClaveCaducada));
        }
        if let Some(x) = p.editar("quitar caducada otra vez", &cu, Some(clave3), |e| e.cuenta.poner(Atributo::ClaveCaducada, false)).await {
            cu = x;
            p.comprobar("quitar caducada otra vez", "caducada", false, cu.cuenta.tiene(Atributo::ClaveCaducada));
        }

        // ── 6. Límite de conexiones ──
        if let Some(x) = p.editar("límite 10", &cu, None, |e| e.cuenta.limite_conexiones = Some(10)).await {
            cu = x;
            p.comprobar("límite 10", "límite", Some(10), cu.cuenta.limite_conexiones);
        }
        if let Some(x) = p.editar("sin límite", &cu, None, |e| e.cuenta.limite_conexiones = None).await {
            cu = x;
            p.comprobar("sin límite", "límite", None, cu.cuenta.limite_conexiones);
        }

        // ── 7. Permisos de servidor ──
        if let Some(x) = p
            .editar("conceder en el servidor", &cu, None, |e| {
                e.permisos.push(permiso("PROCESS", &servidor, C));
                e.permisos.push(permiso("RELOAD", &servidor, C));
                e.permisos.push(permiso("REPLICATION CLIENT", &servidor, C));
            })
            .await
        {
            cu = x;
            p.comprobar("conceder en el servidor", "servidor", pares(&[("PROCESS", C), ("RELOAD", C), ("REPLICATION CLIENT", C)]), en(&cu, &servidor));
        }
        if let Some(x) = p.editar("revocar en el servidor", &cu, None, |e| e.permisos.retain(|q| !(q.ambito == servidor && q.privilegio == "RELOAD"))).await {
            cu = x;
            p.comprobar("revocar en el servidor", "servidor", pares(&[("PROCESS", C), ("REPLICATION CLIENT", C)]), en(&cu, &servidor));
        }

        // ── 8. Permisos de base (con `_` en el nombre) ──
        if let Some(x) = p
            .editar("conceder en base con _", &cu, None, |e| {
                e.permisos.push(permiso("SELECT", &base_guion, C));
                e.permisos.push(permiso("INSERT", &base_guion, C));
                e.permisos.push(permiso("CREATE VIEW", &base_guion, C));
            })
            .await
        {
            cu = x;
            p.comprobar("conceder en base con _", "base con _", pares(&[("CREATE VIEW", C), ("INSERT", C), ("SELECT", C)]), en(&cu, &base_guion));
            p.comprobar("conceder en base con _", "texto del ámbito", format!("Base {BASE_CON_GUION}"), base_guion.texto());
        }
        if let Some(x) = p.editar("revocar en base con _", &cu, None, |e| e.permisos.retain(|q| !(q.ambito == base_guion && q.privilegio == "INSERT"))).await {
            cu = x;
            p.comprobar("revocar en base con _", "base con _", pares(&[("CREATE VIEW", C), ("SELECT", C)]), en(&cu, &base_guion));
        }

        // ── 9. Permisos de tabla ──
        if let Some(x) = p
            .editar("conceder en tabla", &cu, None, |e| {
                e.permisos.push(permiso("SELECT", &tabla, C));
                e.permisos.push(permiso("UPDATE", &tabla, C));
            })
            .await
        {
            cu = x;
            p.comprobar("conceder en tabla", "tabla", pares(&[("SELECT", C), ("UPDATE", C)]), en(&cu, &tabla));
        }

        // ── 10. Permisos de columnas ──
        if let Some(x) = p
            .editar("conceder en columnas", &cu, None, |e| {
                e.permisos.push(de_columnas("INSERT", &tabla, &["a"]));
                e.permisos.push(de_columnas("REFERENCES", &tabla, &["a", "b"]));
            })
            .await
        {
            cu = x;
            p.comprobar(
                "conceder en columnas",
                "columnas",
                vec![("INSERT".to_string(), vec!["a".to_string()]), ("REFERENCES".to_string(), vec!["a".to_string(), "b".to_string()])],
                columnas_en(&cu, &tabla),
            );
        }
        if let Some(x) = p.editar("revocar en columnas", &cu, None, |e| e.permisos.retain(|q| !(q.privilegio == "REFERENCES" && !q.columnas.is_empty()))).await {
            cu = x;
            p.comprobar("revocar en columnas", "columnas", vec![("INSERT".to_string(), vec!["a".to_string()])], columnas_en(&cu, &tabla));
        }

        // ── 11. Permisos de rutinas ──
        if let Some(x) = p
            .editar("conceder en rutinas", &cu, None, |e| {
                e.permisos.push(permiso("EXECUTE", &proc_, C));
                e.permisos.push(permiso("EXECUTE", &func, C));
                e.permisos.push(permiso("ALTER ROUTINE", &func, C));
            })
            .await
        {
            cu = x;
            p.comprobar("conceder en rutinas", "procedimiento", pares(&[("EXECUTE", C)]), en(&cu, &proc_));
            p.comprobar("conceder en rutinas", "función", pares(&[("ALTER ROUTINE", C), ("EXECUTE", C)]), en(&cu, &func));
        }
        if let Some(x) = p.editar("revocar en rutina", &cu, None, |e| e.permisos.retain(|q| !(q.ambito == func && q.privilegio == "ALTER ROUTINE"))).await {
            cu = x;
            p.comprobar("revocar en rutina", "función", pares(&[("EXECUTE", C)]), en(&cu, &func));
        }

        // ── 12. WITH GRANT OPTION y quitar solo la delegación ──
        for (nombre, ambito) in [("servidor", &servidor), ("base con _", &base_guion), ("tabla", &tabla), ("procedimiento", &proc_)] {
            let paso = format!("delegar en {nombre}");
            let antes_n = en(&cu, ambito).len();
            if let Some(x) = p
                .editar(&paso, &cu, None, |e| {
                    if let Some(q) = e.permisos.iter_mut().find(|q| q.ambito == *ambito && q.columnas.is_empty()) {
                        q.estado = D;
                    }
                })
                .await
            {
                cu = x;
                let v = en(&cu, ambito);
                p.comprobar(&paso, "nº de privilegios", antes_n, v.len());
                p.comprobar(&paso, "todos delegables", true, v.iter().all(|(_, e)| *e == D));
            }
            let paso = format!("quitar delegación en {nombre}");
            if let Some(x) = p
                .editar(&paso, &cu, None, |e| {
                    if let Some(q) = e.permisos.iter_mut().find(|q| q.ambito == *ambito && q.columnas.is_empty()) {
                        q.estado = C;
                    }
                })
                .await
            {
                cu = x;
                let v = en(&cu, ambito);
                p.comprobar(&paso, "nº de privilegios (no se quitan)", antes_n, v.len());
                p.comprobar(&paso, "ninguno delegable", true, v.iter().all(|(_, e)| *e == C));
            }
        }
        // Conceder uno nuevo ya delegable en un ámbito sin delegación.
        if let Some(x) = p.editar("conceder delegable", &cu, None, |e| e.permisos.push(permiso("DELETE", &tabla, D))).await {
            cu = x;
            p.comprobar("conceder delegable", "tabla", pares(&[("DELETE", D), ("SELECT", D), ("UPDATE", D)]), en(&cu, &tabla));
        }
        // Quitar los privilegios de la tabla entera dejando el de columnas
        // (que la interfaz enseña pero no edita): ese sigue delegable, así que
        // la delegación del nivel se queda y lo que se dé después sale
        // delegable. Es lo que hace el servidor y lo que espera
        // `ajustar_delegacion`.
        if let Some(x) = p.editar("revocar tabla entera", &cu, None, |e| e.permisos.retain(|q| !(q.ambito == tabla && q.columnas.is_empty()))).await {
            cu = x;
            p.comprobar("revocar tabla entera", "tabla", vec![], en(&cu, &tabla));
        }
        if let Some(x) = p.editar("conceder con columnas delegables", &cu, None, |e| e.permisos.push(permiso("SELECT", &tabla, C))).await {
            cu = x;
            p.comprobar("conceder con columnas delegables", "tabla", pares(&[("SELECT", D)]), en(&cu, &tabla));
        }
        // Revocar todos los delegables de un nivel (también los de columnas)
        // quita también la delegación: lo que se dé después no sale delegable.
        if let Some(x) = p.editar("revocar todo en tabla", &cu, None, |e| e.permisos.retain(|q| q.ambito != tabla)).await {
            cu = x;
            p.comprobar("revocar todo en tabla", "tabla", vec![], en(&cu, &tabla));
            p.comprobar("revocar todo en tabla", "columnas", vec![], columnas_en(&cu, &tabla));
        }
        if let Some(x) = p.editar("conceder tras revocar", &cu, None, |e| e.permisos.push(permiso("SELECT", &tabla, C))).await {
            cu = x;
            p.comprobar("conceder tras revocar", "tabla", pares(&[("SELECT", C)]), en(&cu, &tabla));
        }

        // ── 13. Pertenencia a roles ──
        if let Some(x) = p.editar("añadir al rol", &cu, None, |e| e.cuenta.miembro_de.push(r.into())).await {
            cu = x;
            p.comprobar("añadir al rol", "miembro de", vec![r.to_string()], cu.cuenta.miembro_de.clone());
        }
        if let Some(rl) = rol.clone() {
            // Un rol dentro de otro.
            if let Some(x) = p.editar("rol dentro de rol", &rl, None, |e| e.cuenta.miembro_de.push(r2.into())).await {
                p.comprobar("rol dentro de rol", "miembro de", vec![r2.to_string()], x.cuenta.miembro_de.clone());
                rol = Some(x);
            }
        }
        // Permisos del rol: añadir de tabla y quitar el de servidor.
        if let Some(rl) = rol.clone()
            && let Some(x) = p
                .editar("editar permisos del rol", &rl, None, |e| {
                    e.permisos.retain(|q| q.ambito != servidor);
                    e.permisos.push(permiso("SELECT", &tabla, D));
                })
                .await
        {
            p.comprobar("editar permisos del rol", "servidor", vec![], en(&x, &servidor));
            p.comprobar("editar permisos del rol", "tabla", pares(&[("SELECT", D)]), en(&x, &tabla));
            rol = Some(x);
        }
        // Delegación en el servidor para un rol (se lee de SHOW GRANTS).
        if let Some(rl) = rol.clone()
            && let Some(x) = p.editar("rol: delegable en servidor", &rl, None, |e| e.permisos.push(permiso("RELOAD", &servidor, D))).await
        {
            p.comprobar("rol: delegable en servidor", "servidor", pares(&[("RELOAD", D)]), en(&x, &servidor));
            rol = Some(x);
        }
        if let Some(rl) = rol.clone()
            && let Some(x) = p.editar("rol: quitar delegación en servidor", &rl, None, |e| e.permisos.iter_mut().filter(|q| q.ambito == servidor).for_each(|q| q.estado = C)).await
        {
            p.comprobar("rol: quitar delegación en servidor", "servidor", pares(&[("RELOAD", C)]), en(&x, &servidor));
            rol = Some(x);
        }
        if let Some(x) = p.editar("quitar del rol", &cu, None, |e| e.cuenta.miembro_de.clear()).await {
            cu = x;
            p.comprobar("quitar del rol", "miembro de", Vec::<String>::new(), cu.cuenta.miembro_de.clone());
        }
        // Volver a meterlo para comprobar que renombrar lo conserva.
        if let Some(x) = p.editar("añadir al rol otra vez", &cu, None, |e| e.cuenta.miembro_de.push(r.into())).await {
            cu = x;
        }

        // ── 14. Renombrar ──
        let u2 = "dbc_prueba_u2";
        let permisos_antes = cu.permisos.clone();
        if let Some(x) = p.editar("renombrar", &cu, None, |e| e.cuenta.nombre = u2.into()).await {
            cu = x;
            p.comprobar("renombrar", "nombre", u2.to_string(), cu.cuenta.nombre.clone());
            p.comprobar("renombrar", "nº de permisos conservados", permisos_antes.len(), cu.permisos.len());
            p.comprobar("renombrar", "miembro de", vec![r.to_string()], cu.cuenta.miembro_de.clone());
            if p.detalle(u, Some("127.0.0.1")).await.is_some() {
                p.fallo("renombrar", "el nombre viejo sigue en la lista".into());
            }
        }

        // ── 15. Cambiar el equipo ──
        if let Some(x) = p.editar("cambiar equipo", &cu, None, |e| e.cuenta.host = Some("10.0.%".into())).await {
            cu = x;
            p.comprobar("cambiar equipo", "host", Some("10.0.%".to_string()), cu.cuenta.host.clone());
            p.comprobar("cambiar equipo", "nº de permisos conservados", permisos_antes.len(), cu.permisos.len());
        }
        // Todo junto, como cuando se tocan varias cosas antes de aplicar.
        let u3 = "dbc_prueba_u3";
        if let Some(x) = p
            .editar("varios cambios a la vez", &cu, Some("Cuarta-4"), |e| {
                e.cuenta.nombre = u3.into();
                e.cuenta.host = Some("127.0.0.1".into());
                e.cuenta.poner(Atributo::Bloqueada, true);
                e.cuenta.limite_conexiones = Some(7);
                e.cuenta.miembro_de.clear();
                e.permisos.retain(|q| q.ambito != base_guion);
                e.permisos.push(permiso("DELETE", &base, D));
            })
            .await
        {
            cu = x;
            p.comprobar("varios cambios a la vez", "bloqueada", true, cu.cuenta.tiene(Atributo::Bloqueada));
            p.comprobar("varios cambios a la vez", "límite", Some(7), cu.cuenta.limite_conexiones);
            p.comprobar("varios cambios a la vez", "base", pares(&[("DELETE", D), ("SELECT", D)]), en(&cu, &base));
        }

        // ── 15b. Duplicar con otro nombre y otro equipo ──
        let uc = "dbc_prueba_copia";
        let mut copia = usuarios::duplicado(&cu);
        p.comprobar("duplicar", "nombre vacío", String::new(), copia.cuenta.nombre.clone());
        copia.cuenta.nombre = uc.into();
        copia.cuenta.host = Some("192.168.%".into());
        if let Some(x) = p.crear("duplicar", &copia, Some("Copia-5")).await {
            p.comprobar("duplicar", "permisos", cu.permisos.len(), x.permisos.len());
            let quitar_cuenta = |d: &DetalleCuenta| d.permisos.iter().map(|q| (q.privilegio.clone(), q.ambito.clone(), q.estado, q.columnas.clone())).collect::<Vec<_>>();
            p.comprobar("duplicar", "mismos permisos", quitar_cuenta(&cu), quitar_cuenta(&x));
            p.comprobar("duplicar", "bloqueada", cu.cuenta.tiene(Atributo::Bloqueada), x.cuenta.tiene(Atributo::Bloqueada));
            p.comprobar("duplicar", "límite", cu.cuenta.limite_conexiones, x.cuenta.limite_conexiones);
            p.comprobar("duplicar", "roles", cu.cuenta.miembro_de.clone(), x.cuenta.miembro_de.clone());
            // El original no se toca.
            if let Some(o) = p.detalle(&cu.cuenta.nombre, cu.cuenta.host.as_deref()).await {
                p.comprobar("duplicar", "original intacto", cu.permisos.clone(), o.permisos);
            }
            p.aplicar("borrar la copia", &[Cambio::Borrar(x.cuenta.clone())]).await;
        }

        // ── 16. Quitar todos los permisos ──
        if let Some(x) = p.editar("quitar todos los permisos", &cu, None, |e| e.permisos.clear()).await {
            cu = x;
            p.comprobar("quitar todos los permisos", "permisos", Vec::<Permiso>::new(), cu.permisos.clone());
        }

        // ── 17. Borrar usuario y roles ──
        let borrar = [Some(cu.cuenta.clone()), rol.map(|x| x.cuenta), rol2.map(|x| x.cuenta)];
        for c in borrar.into_iter().flatten() {
            let paso = format!("borrar {}", usuarios::id_cuenta(&c));
            if p.aplicar(&paso, &[Cambio::Borrar(c.clone())]).await.is_some() && p.detalle(&c.nombre, c.host.as_deref()).await.is_some() {
                p.fallo(&paso, "sigue en la lista".into());
            }
        }

        limpiar(&mut *p.s).await;
        let _ = ejecutar(&mut *p.s, &format!("DROP TABLE IF EXISTS {BASE_TRABAJO}.{TABLA}; DROP PROCEDURE IF EXISTS {BASE_TRABAJO}.{PROC}; DROP FUNCTION IF EXISTS {BASE_TRABAJO}.{FUNC}")).await;
        assert!(p.fallos.is_empty(), "{} fallos:\n\n{}", p.fallos.len(), p.fallos.join("\n\n"));
    });
}
