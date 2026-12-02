//! Usuarios, roles y permisos.
//!
//! Modelo común para MySQL, MariaDB, PostgreSQL y SQL Server (SQLite no
//! tiene usuarios): qué cuentas hay, qué atributos y roles tienen y qué
//! privilegios se les han concedido, más el SQL para cambiarlo.
//!
//! No toca la red: la interfaz ejecuta las consultas de lectura
//! ([`consultas_cuentas`], [`consultas_permisos`]), pasa sus filas a
//! [`cuentas_desde`] y [`permisos_desde`], el usuario edita una copia del
//! [`DetalleCuenta`] y [`diferencias`] + [`sql_cambios`] dan las sentencias
//! que hay que ejecutar.
//!
//! Lo propio de cada motor está en `mysql` (MySQL y MariaDB), `postgres` y
//! `sqlserver`. En SQL Server una cuenta es un inicio de sesión (*login*)
//! con, opcionalmente, su usuario en la base de trabajo: los permisos de
//! servidor son del inicio de sesión y los de base, esquema y objetos, del
//! usuario de la base.

use serde::{Deserialize, Serialize};

use crate::{Dialecto, Error, Result};

mod mysql;
mod postgres;
mod sqlserver;

/// Qué es una cuenta.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TipoCuenta {
    /// Puede iniciar sesión (o, en SQL Server, un inicio de sesión).
    #[default]
    Usuario,
    /// Agrupa permisos para dárselos a otras cuentas. En SQL Server, un rol
    /// de la base de trabajo.
    Rol,
    /// Rol fijo de servidor de SQL Server (`sysadmin`, `dbcreator`…) o rol
    /// predefinido de PostgreSQL (`pg_read_all_data`…): no se crea ni se
    /// borra, solo se dan sus miembros.
    RolFijo,
    /// Grupo de Windows (SQL Server).
    Grupo,
}

/// Atributo de una cuenta que se activa o desactiva.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Atributo {
    /// Todo permitido (PostgreSQL `SUPERUSER`).
    Superusuario,
    /// PostgreSQL `CREATEDB`.
    CrearBases,
    /// PostgreSQL `CREATEROLE`.
    CrearRoles,
    /// Puede iniciar sesión (PostgreSQL `LOGIN`; en SQL Server, el inicio
    /// de sesión no está deshabilitado).
    Entrar,
    /// PostgreSQL `REPLICATION`.
    Replicacion,
    /// PostgreSQL `BYPASSRLS`.
    SaltarSeguridadFilas,
    /// PostgreSQL `INHERIT`: usa los permisos de sus roles sin `SET ROLE`.
    Heredar,
    /// Cuenta bloqueada (MySQL y MariaDB `ACCOUNT LOCK`).
    Bloqueada,
    /// La contraseña ha caducado y hay que cambiarla al entrar (MySQL y
    /// MariaDB `PASSWORD EXPIRE`; SQL Server `MUST_CHANGE`).
    ClaveCaducada,
    /// SQL Server `CHECK_POLICY`: la contraseña cumple la política de
    /// Windows.
    PoliticaClaves,
    /// SQL Server `CHECK_EXPIRATION`: la contraseña caduca según la
    /// política.
    CaducidadClaves,
}

impl Atributo {
    /// Nombre corto para los resúmenes de cambios.
    pub fn nombre(self) -> &'static str {
        match self {
            Atributo::Superusuario => "superusuario",
            Atributo::CrearBases => "crear bases de datos",
            Atributo::CrearRoles => "crear roles",
            Atributo::Entrar => "iniciar sesión",
            Atributo::Replicacion => "replicación",
            Atributo::SaltarSeguridadFilas => "saltarse la seguridad por filas",
            Atributo::Heredar => "heredar permisos de sus roles",
            Atributo::Bloqueada => "cuenta bloqueada",
            Atributo::ClaveCaducada => "contraseña caducada",
            Atributo::PoliticaClaves => "política de contraseñas",
            Atributo::CaducidadClaves => "caducidad de contraseñas",
        }
    }
}

/// Atributo que admite un motor, con su texto para la interfaz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InfoAtributo {
    pub atributo: Atributo,
    pub etiqueta: &'static str,
    pub explicacion: &'static str,
    /// Solo para usuarios (no para roles).
    pub solo_usuarios: bool,
}

/// Cuenta (usuario o rol).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Cuenta {
    pub nombre: String,
    /// Equipo desde el que puede entrar (MySQL y MariaDB: `%`, `localhost`,
    /// `192.168.1.%`…). `None` en los demás motores.
    pub host: Option<String>,
    pub tipo: TipoCuenta,
    /// Atributos activos (solo los que admite el motor).
    pub atributos: Vec<Atributo>,
    /// Conexiones simultáneas permitidas (`None` = sin límite).
    pub limite_conexiones: Option<i64>,
    /// Hasta cuándo vale la contraseña (PostgreSQL `VALID UNTIL`), como lo
    /// da el servidor.
    pub caduca: Option<String>,
    /// Forma de autenticarse, informativa: complemento de MySQL
    /// (`caching_sha2_password`…), `SQL_LOGIN` o `WINDOWS_LOGIN`…
    pub autenticacion: Option<String>,
    /// Roles de los que es miembro (en SQL Server, roles de servidor). En
    /// MySQL y MariaDB, con el formato de [`id_cuenta`] si el rol tiene
    /// host distinto de `%`.
    pub miembro_de: Vec<String>,
    /// SQL Server: roles de la base de trabajo de su usuario.
    pub roles_base: Vec<String>,
    /// SQL Server: nombre de su usuario en la base de trabajo, si lo tiene.
    pub usuario_en_base: Option<String>,
    /// Cuenta interna del servidor (`mysql.sys`, `pg_*`, `##MS_…##`,
    /// `sa`…): se puede ver pero la interfaz la oculta por defecto.
    pub de_sistema: bool,
}

impl Cuenta {
    /// ¿Tiene el atributo?
    pub fn tiene(&self, a: Atributo) -> bool {
        self.atributos.contains(&a)
    }

    /// Activa o desactiva un atributo.
    pub fn poner(&mut self, a: Atributo, si: bool) {
        self.atributos.retain(|x| *x != a);
        if si {
            self.atributos.push(a);
        }
    }

    /// ¿Es la misma cuenta (nombre y host, sin distinguir mayúsculas en
    /// el host)?
    pub fn misma(&self, otra: &Cuenta) -> bool {
        self.nombre == otra.nombre && self.host.as_deref().map(str::to_lowercase) == otra.host.as_deref().map(str::to_lowercase)
    }
}

/// Texto que identifica una cuenta para la interfaz y para
/// [`Cuenta::miembro_de`]: `nombre` o, con host, `nombre@host`.
pub fn id_cuenta(c: &Cuenta) -> String {
    match &c.host {
        Some(h) => format!("{}@{h}", c.nombre),
        None => c.nombre.clone(),
    }
}

/// Tipo de objeto de un permiso sobre un objeto concreto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TipoObjetoPermiso {
    Tabla,
    Vista,
    Secuencia,
    /// Función o procedimiento. En PostgreSQL el nombre lleva la firma
    /// (`calcular(integer, text)`), como la da `regprocedure`.
    Rutina,
    /// Procedimiento (MySQL y MariaDB distinguen `PROCEDURE` de
    /// `FUNCTION`).
    Procedimiento,
}

/// Sobre qué se da un permiso.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AmbitoPermiso {
    /// Todo el servidor (MySQL `*.*`; SQL Server, permisos de servidor).
    Servidor,
    /// Una base de datos (MySQL `base.*`; PostgreSQL `DATABASE`; SQL
    /// Server, permisos de la base de trabajo sin `ON`).
    Base(String),
    /// Un esquema (PostgreSQL y SQL Server `SCHEMA`).
    Esquema { base: Option<String>, esquema: String },
    /// Todas las tablas de un esquema (PostgreSQL `ALL TABLES IN SCHEMA`):
    /// solo para conceder o revocar de una vez; la lectura nunca lo da.
    TodasLasTablas { esquema: String },
    /// Un objeto concreto.
    Objeto { base: Option<String>, esquema: Option<String>, nombre: String, tipo: TipoObjetoPermiso },
}

impl AmbitoPermiso {
    /// Texto para la interfaz.
    pub fn texto(&self) -> String {
        match self {
            AmbitoPermiso::Servidor => "Todo el servidor".into(),
            // Sin el escape de los comodines de MySQL (`mi\_base`); un
            // patrón de verdad (`ventas_%`) se ve tal cual.
            AmbitoPermiso::Base(b) => format!("Base {}", mysql::quitar_escape(b)),
            AmbitoPermiso::Esquema { base: Some(b), esquema } => format!("Esquema {b}.{esquema}"),
            AmbitoPermiso::Esquema { base: None, esquema } => format!("Esquema {esquema}"),
            AmbitoPermiso::TodasLasTablas { esquema } => format!("Todas las tablas de {esquema}"),
            AmbitoPermiso::Objeto { base, esquema, nombre, .. } => {
                let mut v: Vec<&str> = Vec::new();
                if let Some(b) = base {
                    v.push(b);
                }
                if let Some(e) = esquema {
                    v.push(e);
                }
                v.push(nombre);
                v.join(".")
            }
        }
    }
}

/// Estado de un permiso.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum EstadoPermiso {
    #[default]
    Concedido,
    /// Concedido y puede darlo a otros (`WITH GRANT OPTION`).
    ConDelegacion,
    /// Denegado explícitamente (SQL Server `DENY`): gana a lo que den sus
    /// roles.
    Denegado,
}

/// Un privilegio sobre un ámbito.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Permiso {
    /// En mayúsculas, como en el SQL (`SELECT`, `CREATE VIEW`…).
    pub privilegio: String,
    pub ambito: AmbitoPermiso,
    pub estado: EstadoPermiso,
    /// Solo estas columnas (permisos por columna); vacío = todo el objeto.
    pub columnas: Vec<String>,
}

impl Permiso {
    /// ¿Es el mismo privilegio sobre lo mismo (sin mirar el estado)?
    pub fn mismo(&self, otro: &Permiso) -> bool {
        self.privilegio.eq_ignore_ascii_case(&otro.privilegio) && self.ambito == otro.ambito && columnas_iguales(&self.columnas, &otro.columnas)
    }
}

fn columnas_iguales(a: &[String], b: &[String]) -> bool {
    let n = |v: &[String]| {
        let mut x: Vec<String> = v.iter().map(|c| c.to_lowercase()).collect();
        x.sort();
        x
    };
    n(a) == n(b)
}

/// Cuenta con sus permisos.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DetalleCuenta {
    pub cuenta: Cuenta,
    pub permisos: Vec<Permiso>,
}

/// Consulta de lectura. Las columnas llevan alias fijos que leen
/// [`cuentas_desde`] y [`permisos_desde`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsultaLectura {
    pub sql: String,
    /// Puede fallar (tabla que no existe en esa versión, falta de
    /// permiso): entonces se pasa `None` y se sigue sin esos datos.
    pub opcional: bool,
}

/// Resultado de una consulta de lectura: nombres de columna y filas
/// (`None` = NULL; los demás valores, como texto).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Conjunto {
    pub columnas: Vec<String>,
    pub filas: Vec<Vec<Option<String>>>,
}

impl Conjunto {
    /// Posición de una columna (sin distinguir mayúsculas).
    pub fn columna(&self, nombre: &str) -> Option<usize> {
        self.columnas.iter().position(|c| c.eq_ignore_ascii_case(nombre))
    }

    /// Valor de una columna en una fila.
    pub fn valor<'a>(&self, fila: &'a [Option<String>], nombre: &str) -> Option<&'a str> {
        fila.get(self.columna(nombre)?)?.as_deref()
    }

    /// Valor como booleano (`Y`, `YES`, `t`, `true`, `1`, `on`).
    pub fn si(&self, fila: &[Option<String>], nombre: &str) -> bool {
        self.valor(fila, nombre).is_some_and(es_verdadero)
    }
}

/// ¿Es un valor verdadero tal como lo dan los servidores?
pub fn es_verdadero(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "y" | "yes" | "t" | "true" | "1" | "on" | "sí" | "si")
}

/// Un cambio que se aplica con una o varias sentencias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cambio {
    /// Crear la cuenta con sus atributos y, si se da, contraseña. En SQL
    /// Server, si `cuenta.usuario_en_base` tiene valor, también su usuario
    /// en la base de trabajo.
    Crear { cuenta: Cuenta, clave: Option<String> },
    Borrar(Cuenta),
    Renombrar { cuenta: Cuenta, nuevo: String },
    /// MySQL y MariaDB: cambiar el host (se hace con `RENAME USER`).
    CambiarHost { cuenta: Cuenta, nuevo: String },
    CambiarClave { cuenta: Cuenta, clave: String },
    /// SQL Server: contraseña nueva quitando a la vez la política y la
    /// caducidad de contraseñas (con «Contraseña caducada» activa no se
    /// pueden quitar por separado). En los demás motores, como
    /// [`Cambio::CambiarClave`].
    CambiarClaveSinPolitica { cuenta: Cuenta, clave: String },
    Atributo { cuenta: Cuenta, atributo: Atributo, activo: bool },
    LimiteConexiones { cuenta: Cuenta, limite: Option<i64> },
    /// PostgreSQL `VALID UNTIL` (`None` = siempre).
    Caducidad { cuenta: Cuenta, hasta: Option<String> },
    /// Conceder (o denegar, según su estado) un permiso.
    Conceder { cuenta: Cuenta, permiso: Permiso },
    /// Quitar el permiso (también la denegación).
    Revocar { cuenta: Cuenta, permiso: Permiso },
    /// Quitar solo la posibilidad de darlo a otros.
    QuitarDelegacion { cuenta: Cuenta, permiso: Permiso },
    AnadirARol { cuenta: Cuenta, rol: String },
    QuitarDeRol { cuenta: Cuenta, rol: String },
    /// SQL Server: rol de la base de trabajo.
    AnadirARolDeBase { cuenta: Cuenta, rol: String },
    QuitarDeRolDeBase { cuenta: Cuenta, rol: String },
    /// SQL Server: crear el usuario de la base de trabajo para el inicio
    /// de sesión (`CREATE USER … FOR LOGIN …`).
    CrearUsuarioEnBase { cuenta: Cuenta, usuario: String },
    /// SQL Server: quitar el usuario de la base de trabajo.
    BorrarUsuarioEnBase { cuenta: Cuenta },
}

impl Cambio {
    /// Texto corto para la interfaz.
    pub fn texto(&self) -> String {
        match self {
            Cambio::Crear { cuenta, .. } => format!("Crear {}", id_cuenta(cuenta)),
            Cambio::Borrar(c) => format!("Borrar {}", id_cuenta(c)),
            Cambio::Renombrar { cuenta, nuevo } => format!("Renombrar {} a {nuevo}", id_cuenta(cuenta)),
            Cambio::CambiarHost { cuenta, nuevo } => format!("Cambiar el equipo de {} a {nuevo}", id_cuenta(cuenta)),
            Cambio::CambiarClave { cuenta, .. } => format!("Cambiar la contraseña de {}", id_cuenta(cuenta)),
            Cambio::CambiarClaveSinPolitica { cuenta, .. } => {
                format!("Cambiar la contraseña de {} y quitar la política de contraseñas", id_cuenta(cuenta))
            }
            Cambio::Atributo { cuenta, atributo, activo } => {
                format!("{} «{}» en {}", if *activo { "Activar" } else { "Desactivar" }, atributo.nombre(), id_cuenta(cuenta))
            }
            Cambio::LimiteConexiones { cuenta, .. } => format!("Límite de conexiones de {}", id_cuenta(cuenta)),
            Cambio::Caducidad { cuenta, .. } => format!("Caducidad de {}", id_cuenta(cuenta)),
            Cambio::Conceder { permiso, .. } => format!(
                "{} {} sobre {}",
                if permiso.estado == EstadoPermiso::Denegado { "Denegar" } else { "Conceder" },
                permiso.privilegio,
                permiso.ambito.texto()
            ),
            Cambio::Revocar { permiso, .. } => format!("Quitar {} sobre {}", permiso.privilegio, permiso.ambito.texto()),
            Cambio::QuitarDelegacion { permiso, .. } => {
                format!("Quitar la delegación de {} sobre {}", permiso.privilegio, permiso.ambito.texto())
            }
            Cambio::AnadirARol { rol, .. } | Cambio::AnadirARolDeBase { rol, .. } => format!("Añadir al rol {rol}"),
            Cambio::QuitarDeRol { rol, .. } | Cambio::QuitarDeRolDeBase { rol, .. } => format!("Quitar del rol {rol}"),
            Cambio::CrearUsuarioEnBase { usuario, .. } => format!("Crear el usuario {usuario} en la base"),
            Cambio::BorrarUsuarioEnBase { .. } => "Quitar el usuario de la base".into(),
        }
    }
}

/// ¿Tiene el motor usuarios y permisos?
pub fn admite(d: Dialecto) -> bool {
    d != Dialecto::Sqlite
}

fn sin_usuarios(d: Dialecto) -> Error {
    Error::NoSoportado { operacion: "usuarios y permisos".into(), dialecto: d }
}

/// Atributos que admite el motor.
pub fn atributos(d: Dialecto) -> &'static [InfoAtributo] {
    match d {
        Dialecto::MySql | Dialecto::MariaDb => mysql::atributos(d),
        Dialecto::Postgres => postgres::atributos(),
        Dialecto::SqlServer => sqlserver::atributos(),
        Dialecto::Sqlite => &[],
    }
}

/// Privilegios que se pueden dar sobre un ámbito, en el orden en que se
/// muestran.
pub fn privilegios(d: Dialecto, ambito: &AmbitoPermiso) -> &'static [&'static str] {
    match d {
        Dialecto::MySql | Dialecto::MariaDb => mysql::privilegios(d, ambito),
        Dialecto::Postgres => postgres::privilegios(ambito),
        Dialecto::SqlServer => sqlserver::privilegios(ambito),
        Dialecto::Sqlite => &[],
    }
}

/// ¿Se pueden crear roles (no solo usuarios)?
pub fn admite_roles(d: Dialecto) -> bool {
    !matches!(d, Dialecto::Sqlite)
}

/// SQL Server: ¿es un rol de servidor? (Los demás roles son de la base de
/// trabajo y van en [`Cuenta::roles_base`].) En los otros motores, todos
/// los roles van en [`Cuenta::miembro_de`].
pub fn es_rol_de_servidor(d: Dialecto, c: &Cuenta) -> bool {
    match d {
        Dialecto::SqlServer => matches!(c.tipo, TipoCuenta::Rol | TipoCuenta::RolFijo) && c.autenticacion.as_deref() == Some("SERVER_ROLE"),
        _ => matches!(c.tipo, TipoCuenta::Rol | TipoCuenta::RolFijo),
    }
}

/// SQL Server: ¿es un rol de la base de trabajo?
pub fn es_rol_de_base(d: Dialecto, c: &Cuenta) -> bool {
    d == Dialecto::SqlServer && matches!(c.tipo, TipoCuenta::Rol | TipoCuenta::RolFijo) && c.autenticacion.as_deref() != Some("SERVER_ROLE")
}

/// Nombre de una base elegida de la lista para un permiso sobre ella. En
/// MySQL y MariaDB `_` y `%` son comodines en el nombre de base de un
/// `GRANT`: se escapan para que el permiso valga solo para esa base y no
/// para todas las que encajen con el patrón.
pub fn base_para_permiso(d: Dialecto, nombre: &str) -> String {
    match d {
        Dialecto::MySql | Dialecto::MariaDb => mysql::escapar_comodines(nombre),
        _ => nombre.to_string(),
    }
}

/// ¿Existe `DENY`?
pub fn admite_denegar(d: Dialecto) -> bool {
    d == Dialecto::SqlServer
}

/// ¿Las cuentas llevan host?
pub fn usa_host(d: Dialecto) -> bool {
    matches!(d, Dialecto::MySql | Dialecto::MariaDb)
}

/// Consultas para leer las cuentas, en orden. `base` es la base de
/// trabajo (SQL Server lee los usuarios y roles de esa base).
pub fn consultas_cuentas(d: Dialecto, base: Option<&str>) -> Result<Vec<ConsultaLectura>> {
    match d {
        Dialecto::MySql | Dialecto::MariaDb => Ok(mysql::consultas_cuentas(d)),
        Dialecto::Postgres => Ok(postgres::consultas_cuentas()),
        Dialecto::SqlServer => Ok(sqlserver::consultas_cuentas(base)),
        Dialecto::Sqlite => Err(sin_usuarios(d)),
    }
}

/// Cuentas a partir de los resultados de [`consultas_cuentas`] (mismo
/// orden; `None` para las opcionales que fallaron). Ordenadas: primero
/// usuarios, luego roles; por nombre.
pub fn cuentas_desde(d: Dialecto, conjuntos: &[Option<Conjunto>]) -> Vec<Cuenta> {
    let mut v = match d {
        Dialecto::MySql | Dialecto::MariaDb => mysql::cuentas_desde(d, conjuntos),
        Dialecto::Postgres => postgres::cuentas_desde(conjuntos),
        Dialecto::SqlServer => sqlserver::cuentas_desde(conjuntos),
        Dialecto::Sqlite => Vec::new(),
    };
    v.sort_by(|a, b| {
        (a.tipo != TipoCuenta::Usuario, a.nombre.to_lowercase(), a.host.clone()).cmp(&(b.tipo != TipoCuenta::Usuario, b.nombre.to_lowercase(), b.host.clone()))
    });
    v
}

/// Consultas para leer los permisos de una cuenta.
pub fn consultas_permisos(d: Dialecto, cuenta: &Cuenta, base: Option<&str>) -> Result<Vec<ConsultaLectura>> {
    match d {
        Dialecto::MySql | Dialecto::MariaDb => Ok(mysql::consultas_permisos(d, cuenta)),
        Dialecto::Postgres => Ok(postgres::consultas_permisos(cuenta)),
        Dialecto::SqlServer => Ok(sqlserver::consultas_permisos(cuenta, base)),
        Dialecto::Sqlite => Err(sin_usuarios(d)),
    }
}

/// Permisos a partir de los resultados de [`consultas_permisos`],
/// ordenados por ámbito (servidor, bases, esquemas, objetos) y privilegio.
pub fn permisos_desde(d: Dialecto, cuenta: &Cuenta, base: Option<&str>, conjuntos: &[Option<Conjunto>]) -> Vec<Permiso> {
    let mut v = match d {
        Dialecto::MySql | Dialecto::MariaDb => mysql::permisos_desde(d, cuenta, conjuntos),
        Dialecto::Postgres => postgres::permisos_desde(cuenta, conjuntos),
        Dialecto::SqlServer => sqlserver::permisos_desde(cuenta, base, conjuntos),
        Dialecto::Sqlite => Vec::new(),
    };
    v.sort_by_key(|p| (orden_ambito(&p.ambito), p.ambito.texto().to_lowercase(), p.privilegio.clone()));
    v.dedup_by(|a, b| a.mismo(b) && a.estado == b.estado);
    v
}

fn orden_ambito(a: &AmbitoPermiso) -> u8 {
    match a {
        AmbitoPermiso::Servidor => 0,
        AmbitoPermiso::Base(_) => 1,
        AmbitoPermiso::Esquema { .. } => 2,
        AmbitoPermiso::TodasLasTablas { .. } => 3,
        AmbitoPermiso::Objeto { .. } => 4,
    }
}

/// Cambios para pasar de `antes` a `despues` (la misma cuenta editada),
/// en un orden que se puede ejecutar: primero nombre y host, luego
/// atributos, roles y permisos. `clave` es la contraseña nueva, si se ha
/// escrito una.
pub fn diferencias(antes: &DetalleCuenta, despues: &DetalleCuenta, clave: Option<&str>) -> Vec<Cambio> {
    let mut v = Vec::new();
    let mut actual = antes.cuenta.clone();
    if despues.cuenta.nombre != actual.nombre {
        v.push(Cambio::Renombrar { cuenta: actual.clone(), nuevo: despues.cuenta.nombre.clone() });
        // En SQL Server el usuario de la base que se llamaba como el inicio
        // de sesión se renombra con él.
        if actual.usuario_en_base.as_deref() == Some(actual.nombre.as_str()) {
            actual.usuario_en_base = Some(despues.cuenta.nombre.clone());
        }
        actual.nombre = despues.cuenta.nombre.clone();
    }
    if let (Some(a), Some(b)) = (&actual.host, &despues.cuenta.host)
        && !a.eq_ignore_ascii_case(b)
    {
        v.push(Cambio::CambiarHost { cuenta: actual.clone(), nuevo: b.clone() });
        actual.host = Some(b.clone());
    }
    let clave = clave.filter(|c| !c.is_empty());
    // La contraseña nueva va después de los atributos (en SQL Server
    // MUST_CHANGE exige que ya estén CHECK_POLICY y CHECK_EXPIRATION),
    // salvo cuando se quita «Contraseña caducada»: entonces va antes, porque
    // con MUST_CHANGE activo SQL Server no deja quitar la política ni la
    // caducidad. La cuenta del cambio lleva los atributos finales: si sigue
    // marcada «Contraseña caducada», la contraseña nueva se da ya caducada.
    let clave_primero = antes.cuenta.tiene(Atributo::ClaveCaducada) && !despues.cuenta.tiene(Atributo::ClaveCaducada);
    // Si además se quita la política, va en la misma sentencia.
    let sin_politica = clave_primero && clave.is_some() && antes.cuenta.tiene(Atributo::PoliticaClaves) && !despues.cuenta.tiene(Atributo::PoliticaClaves);
    let cambio_clave = |actual: &Cuenta| {
        clave.map(|c| {
            let mut cuenta = actual.clone();
            cuenta.atributos = despues.cuenta.atributos.clone();
            if sin_politica {
                Cambio::CambiarClaveSinPolitica { cuenta, clave: c.to_string() }
            } else {
                Cambio::CambiarClave { cuenta, clave: c.to_string() }
            }
        })
    };
    if clave_primero && let Some(c) = cambio_clave(&actual) {
        v.push(c);
    }
    // Atributos en un orden fijo.
    let todos = [
        Atributo::Superusuario,
        Atributo::CrearBases,
        Atributo::CrearRoles,
        Atributo::Entrar,
        Atributo::Replicacion,
        Atributo::SaltarSeguridadFilas,
        Atributo::Heredar,
        Atributo::Bloqueada,
        Atributo::ClaveCaducada,
        Atributo::PoliticaClaves,
        Atributo::CaducidadClaves,
    ];
    for a in todos {
        // «Contraseña caducada» se pone o se quita junto con la contraseña
        // nueva (MySQL, MariaDB y SQL Server no saben hacerlo por separado).
        if a == Atributo::ClaveCaducada && clave.is_some() {
            continue;
        }
        if sin_politica && matches!(a, Atributo::PoliticaClaves | Atributo::CaducidadClaves) {
            continue;
        }
        let (x, y) = (antes.cuenta.tiene(a), despues.cuenta.tiene(a));
        if x != y {
            v.push(Cambio::Atributo { cuenta: actual.clone(), atributo: a, activo: y });
        }
    }
    if !clave_primero && let Some(c) = cambio_clave(&actual) {
        v.push(c);
    }
    if antes.cuenta.limite_conexiones != despues.cuenta.limite_conexiones {
        v.push(Cambio::LimiteConexiones { cuenta: actual.clone(), limite: despues.cuenta.limite_conexiones });
    }
    if antes.cuenta.caduca != despues.cuenta.caduca {
        v.push(Cambio::Caducidad { cuenta: actual.clone(), hasta: despues.cuenta.caduca.clone() });
    }
    // Usuario en la base (SQL Server): antes que sus roles y permisos.
    match (&antes.cuenta.usuario_en_base, &despues.cuenta.usuario_en_base) {
        (None, Some(u)) => {
            v.push(Cambio::CrearUsuarioEnBase { cuenta: actual.clone(), usuario: u.clone() });
            actual.usuario_en_base = Some(u.clone());
        }
        (Some(_), None) => {
            v.push(Cambio::BorrarUsuarioEnBase { cuenta: actual.clone() });
        }
        _ => {}
    }
    let tiene = |l: &[String], r: &str| l.iter().any(|x| x.eq_ignore_ascii_case(r));
    for r in &antes.cuenta.miembro_de {
        if !tiene(&despues.cuenta.miembro_de, r) {
            v.push(Cambio::QuitarDeRol { cuenta: actual.clone(), rol: r.clone() });
        }
    }
    for r in &despues.cuenta.miembro_de {
        if !tiene(&antes.cuenta.miembro_de, r) {
            v.push(Cambio::AnadirARol { cuenta: actual.clone(), rol: r.clone() });
        }
    }
    if tiene_principal_de_base(&despues.cuenta) {
        for r in &antes.cuenta.roles_base {
            if !tiene(&despues.cuenta.roles_base, r) {
                v.push(Cambio::QuitarDeRolDeBase { cuenta: actual.clone(), rol: r.clone() });
            }
        }
        for r in &despues.cuenta.roles_base {
            if !tiene(&antes.cuenta.roles_base, r) {
                v.push(Cambio::AnadirARolDeBase { cuenta: actual.clone(), rol: r.clone() });
            }
        }
    }
    // Permisos: primero lo que se quita, luego lo que se da.
    for p in &antes.permisos {
        match despues.permisos.iter().find(|q| q.mismo(p)) {
            None => v.push(Cambio::Revocar { cuenta: actual.clone(), permiso: p.clone() }),
            Some(q) if p.estado == EstadoPermiso::ConDelegacion && q.estado == EstadoPermiso::Concedido => {
                v.push(Cambio::QuitarDelegacion { cuenta: actual.clone(), permiso: p.clone() });
            }
            // De denegado a concedido o al revés: en SQL Server GRANT y DENY
            // sustituyen al otro, pero se quita antes para que quede claro.
            Some(q) if (p.estado == EstadoPermiso::Denegado) != (q.estado == EstadoPermiso::Denegado) => {
                v.push(Cambio::Revocar { cuenta: actual.clone(), permiso: p.clone() });
            }
            _ => {}
        }
    }
    for q in &despues.permisos {
        let nuevo = match antes.permisos.iter().find(|p| p.mismo(q)) {
            None => true,
            Some(p) => p.estado != q.estado && !(p.estado == EstadoPermiso::ConDelegacion && q.estado == EstadoPermiso::Concedido),
        };
        if nuevo {
            v.push(Cambio::Conceder { cuenta: actual.clone(), permiso: q.clone() });
        }
    }
    v
}

/// SQL Server: ¿la cuenta existe (o existirá) como principal de la base de
/// trabajo, que es a quien se dan los roles de la base? Un inicio de sesión
/// con su usuario en la base, un usuario de la base o un rol de la base.
pub fn tiene_principal_de_base(c: &Cuenta) -> bool {
    c.usuario_en_base.is_some() || matches!(c.autenticacion.as_deref(), Some("DATABASE_ROLE" | "DATABASE_USER"))
}

/// ¿La delegación (`WITH GRANT OPTION`) es de todo el nivel y no de cada
/// privilegio? Así es en MySQL y MariaDB: dar la delegación de un
/// privilegio sobre una base la da para todos los de esa base, y quitarla
/// la quita de todos.
pub fn delegacion_por_ambito(d: Dialecto) -> bool {
    matches!(d, Dialecto::MySql | Dialecto::MariaDb)
}

/// Privilegios que comparten la delegación: los de un mismo ámbito. En
/// MySQL 8 los privilegios dinámicos del servidor (`BACKUP_ADMIN`,
/// `SYSTEM_USER`…) son la excepción: cada uno lleva su propia delegación.
fn grupo_delegacion(d: Dialecto, p: &Permiso) -> (AmbitoPermiso, Option<String>) {
    if d == Dialecto::MySql && p.ambito == AmbitoPermiso::Servidor && !mysql::es_estatico_de_servidor(&p.privilegio) {
        (p.ambito.clone(), Some(p.privilegio.trim().to_uppercase()))
    } else {
        (p.ambito.clone(), None)
    }
}

/// En MySQL y MariaDB deja la delegación igual en todos los privilegios
/// concedidos de cada ámbito, como la dejará el servidor: si en un ámbito
/// se ha dado la delegación a algún privilegio que no la tenía, la tienen
/// todos; si se ha quitado a alguno que la tenía, se quita a todos. En los
/// demás motores no cambia nada.
pub fn ajustar_delegacion(d: Dialecto, antes: &DetalleCuenta, despues: &mut DetalleCuenta) {
    if !delegacion_por_ambito(d) {
        return;
    }
    let grupos: Vec<(AmbitoPermiso, Option<String>)> = {
        let mut v = Vec::new();
        for p in &despues.permisos {
            let g = grupo_delegacion(d, p);
            if !v.contains(&g) {
                v.push(g);
            }
        }
        v
    };
    for g in grupos {
        let de = |p: &Permiso| grupo_delegacion(d, p) == g;
        let antes_del = |p: &Permiso| antes.permisos.iter().find(|q| q.mismo(p)).map(|q| q.estado);
        let delegaba = antes.permisos.iter().any(|q| de(q) && q.estado == EstadoPermiso::ConDelegacion);
        let ganado = despues.permisos.iter().any(|p| de(p) && p.estado == EstadoPermiso::ConDelegacion && antes_del(p) != Some(EstadoPermiso::ConDelegacion));
        let perdido = despues.permisos.iter().any(|p| de(p) && p.estado == EstadoPermiso::Concedido && antes_del(p) == Some(EstadoPermiso::ConDelegacion));
        let estado = if perdido {
            EstadoPermiso::Concedido
        } else if ganado || delegaba && despues.permisos.iter().any(|p| de(p) && p.estado == EstadoPermiso::ConDelegacion) {
            EstadoPermiso::ConDelegacion
        } else {
            continue;
        };
        for p in despues.permisos.iter_mut().filter(|p| de(p) && p.estado != EstadoPermiso::Denegado) {
            p.estado = estado;
        }
    }
}

/// [`diferencias`] con lo propio de cada motor. En MySQL y MariaDB, si en
/// un ámbito deja de haber privilegios con delegación (porque se quitan o
/// porque se revocan todos), se quita también la delegación del nivel: si
/// no, el servidor la conserva (como `USAGE … WITH GRANT OPTION`) y lo que
/// se conceda después saldría delegable. Y la delegación se quita una sola
/// vez por ámbito.
pub fn diferencias_en(d: Dialecto, antes: &DetalleCuenta, despues: &DetalleCuenta, clave: Option<&str>) -> Vec<Cambio> {
    let mut despues = despues.clone();
    ajustar_delegacion(d, antes, &mut despues);
    let mut v = diferencias(antes, &despues, clave);
    if !delegacion_por_ambito(d) {
        return v;
    }
    let mut quitadas: Vec<(AmbitoPermiso, Option<String>)> = Vec::new();
    v.retain(|c| match c {
        Cambio::QuitarDelegacion { permiso, .. } => {
            let g = grupo_delegacion(d, permiso);
            if quitadas.contains(&g) {
                false
            } else {
                quitadas.push(g);
                true
            }
        }
        _ => true,
    });
    // Con el nombre y el equipo finales (van después de renombrar).
    let cuenta = despues.cuenta.clone();
    for p in &antes.permisos {
        let g = grupo_delegacion(d, p);
        let sigue = despues.permisos.iter().any(|q| grupo_delegacion(d, q) == g && q.estado == EstadoPermiso::ConDelegacion);
        if p.estado == EstadoPermiso::ConDelegacion && !sigue && !quitadas.contains(&g) {
            quitadas.push(g);
            v.push(Cambio::QuitarDelegacion { cuenta: cuenta.clone(), permiso: p.clone() });
        }
    }
    // MySQL: quitar la delegación de los privilegios estáticos del servidor
    // (`REVOKE GRANT OPTION ON *.*`) puede llevarse también la de los
    // dinámicos; los que deben seguir delegables se vuelven a dar después.
    if d == Dialecto::MySql && quitadas.contains(&(AmbitoPermiso::Servidor, None)) {
        for q in despues.permisos.iter().filter(|q| grupo_delegacion(d, q).1.is_some() && q.estado == EstadoPermiso::ConDelegacion) {
            let ya = v.iter().any(|c| matches!(c, Cambio::Conceder { permiso, .. } if permiso.mismo(q) && permiso.estado == EstadoPermiso::ConDelegacion));
            if !ya {
                v.push(Cambio::Conceder { cuenta: cuenta.clone(), permiso: q.clone() });
            }
        }
    }
    v
}

/// ¿Se puede duplicar la cuenta? Los roles fijos y los grupos de Windows
/// no se crean con otro nombre.
pub fn se_puede_duplicar(c: &Cuenta) -> bool {
    matches!(c.tipo, TipoCuenta::Usuario | TipoCuenta::Rol)
}

/// Cuenta nueva con lo mismo que `origen` (equipo, atributos, límite,
/// caducidad, roles y permisos) y el nombre vacío para escribir el otro.
/// En SQL Server, si el origen tiene usuario en la base de trabajo, la
/// copia también lo lleva, con el nombre por escribir. Se crea con
/// [`cambios_crear`].
pub fn duplicado(origen: &DetalleCuenta) -> DetalleCuenta {
    let mut cuenta = origen.cuenta.clone();
    cuenta.nombre = String::new();
    cuenta.de_sistema = false;
    if cuenta.usuario_en_base.is_some() {
        cuenta.usuario_en_base = Some(String::new());
    }
    DetalleCuenta { cuenta, permisos: origen.permisos.clone() }
}

/// Cambios para crear una cuenta nueva con sus permisos.
pub fn cambios_crear(nueva: &DetalleCuenta, clave: Option<&str>) -> Vec<Cambio> {
    let mut cuenta = nueva.cuenta.clone();
    let miembro = std::mem::take(&mut cuenta.miembro_de);
    let roles_base = std::mem::take(&mut cuenta.roles_base);
    let mut v = vec![Cambio::Crear { cuenta: cuenta.clone(), clave: clave.filter(|c| !c.is_empty()).map(str::to_string) }];
    for r in miembro {
        v.push(Cambio::AnadirARol { cuenta: cuenta.clone(), rol: r });
    }
    if tiene_principal_de_base(&cuenta) {
        for r in roles_base {
            v.push(Cambio::AnadirARolDeBase { cuenta: cuenta.clone(), rol: r });
        }
    }
    for p in &nueva.permisos {
        v.push(Cambio::Conceder { cuenta: cuenta.clone(), permiso: p.clone() });
    }
    v
}

/// Sentencias de un cambio (sin `;` final).
pub fn sql_cambio(d: Dialecto, c: &Cambio) -> Result<Vec<String>> {
    match d {
        Dialecto::MySql | Dialecto::MariaDb => mysql::sql_cambio(d, c),
        Dialecto::Postgres => postgres::sql_cambio(c),
        Dialecto::SqlServer => sqlserver::sql_cambio(c),
        Dialecto::Sqlite => Err(sin_usuarios(d)),
    }
}

/// Script con todas las sentencias de los cambios, una por línea y
/// terminadas en `;`.
pub fn sql_cambios(d: Dialecto, cambios: &[Cambio]) -> Result<String> {
    let mut s = String::new();
    for c in cambios {
        for x in sql_cambio(d, c)? {
            s.push_str(x.trim_end_matches(';'));
            s.push_str(";\n");
        }
    }
    // MySQL y MariaDB: con NO_BACKSLASH_ESCAPES una contraseña con `\` se
    // guardaría con la barra duplicada. Se quita el modo mientras se aplica
    // y se deja como estaba.
    if matches!(d, Dialecto::MySql | Dialecto::MariaDb) && s.contains('\\') {
        s = format!(
            "SET @dbc_modo = @@SESSION.sql_mode;\nSET SESSION sql_mode = REPLACE(@@SESSION.sql_mode, 'NO_BACKSLASH_ESCAPES', '');\n{s}SET SESSION sql_mode = @dbc_modo;\n"
        );
    }
    Ok(s)
}

/// Comprueba un nombre de cuenta antes de crearla o renombrarla.
pub fn validar_nombre(d: Dialecto, nombre: &str) -> Result<()> {
    let n = nombre.trim();
    if n.is_empty() {
        return Err(Error::Invalido("El nombre no puede estar vacío".into()));
    }
    if n != nombre {
        return Err(Error::Invalido("El nombre no puede empezar ni acabar con espacios".into()));
    }
    let maximo = match d {
        Dialecto::MySql => 32,
        Dialecto::MariaDb => 128,
        Dialecto::Postgres => 63,
        Dialecto::SqlServer => 128,
        Dialecto::Sqlite => 0,
    };
    if n.chars().count() > maximo {
        return Err(Error::Invalido(format!("El nombre es demasiado largo: como mucho {maximo} caracteres")));
    }
    if n.contains('\0') {
        return Err(Error::Invalido("El nombre tiene caracteres no válidos".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cuenta(n: &str) -> Cuenta {
        Cuenta { nombre: n.into(), ..Default::default() }
    }

    fn permiso(p: &str, a: AmbitoPermiso, e: EstadoPermiso) -> Permiso {
        Permiso { privilegio: p.into(), ambito: a, estado: e, columnas: vec![] }
    }

    #[test]
    fn diferencias_en_orden() {
        let base = AmbitoPermiso::Base("tienda".into());
        let antes = DetalleCuenta {
            cuenta: Cuenta { nombre: "ana".into(), host: Some("%".into()), atributos: vec![Atributo::Bloqueada], miembro_de: vec!["lectores".into()], ..Default::default() },
            permisos: vec![
                permiso("SELECT", base.clone(), EstadoPermiso::ConDelegacion),
                permiso("DELETE", base.clone(), EstadoPermiso::Concedido),
            ],
        };
        let mut despues = antes.clone();
        despues.cuenta.nombre = "ana2".into();
        despues.cuenta.poner(Atributo::Bloqueada, false);
        despues.cuenta.miembro_de = vec!["escritores".into()];
        despues.permisos = vec![permiso("SELECT", base.clone(), EstadoPermiso::Concedido), permiso("INSERT", base.clone(), EstadoPermiso::Concedido)];
        let v = diferencias(&antes, &despues, Some("nueva"));
        let tipos: Vec<String> = v.iter().map(|c| format!("{c:?}").split([' ', '{', '(']).next().unwrap_or_default().to_string()).collect();
        assert_eq!(tipos, ["Renombrar", "Atributo", "CambiarClave", "QuitarDeRol", "AnadirARol", "QuitarDelegacion", "Revocar", "Conceder"]);
        // Después de renombrar, el resto va con el nombre nuevo.
        assert!(matches!(&v[2], Cambio::CambiarClave { cuenta, .. } if cuenta.nombre == "ana2"));
        // «Contraseña caducada» viaja con la contraseña nueva.
        let mut d2 = antes.clone();
        d2.cuenta.poner(Atributo::ClaveCaducada, true);
        let v = diferencias(&antes, &d2, Some("x"));
        assert!(matches!(&v[..], [Cambio::CambiarClave { cuenta, .. }] if cuenta.tiene(Atributo::ClaveCaducada)));
        let v = diferencias(&d2, &antes, Some("x"));
        assert!(matches!(&v[..], [Cambio::CambiarClave { cuenta, .. }] if !cuenta.tiene(Atributo::ClaveCaducada)));
        assert!(matches!(&diferencias(&antes, &d2, None)[..], [Cambio::Atributo { atributo: Atributo::ClaveCaducada, activo: true, .. }]));
        assert!(diferencias(&antes, &antes, None).is_empty());
        assert!(diferencias(&antes, &antes, Some("")).is_empty());
    }

    #[test]
    fn denegar_y_conceder() {
        let o = AmbitoPermiso::Objeto { base: None, esquema: Some("dbo".into()), nombre: "t".into(), tipo: TipoObjetoPermiso::Tabla };
        let antes = DetalleCuenta { cuenta: cuenta("u"), permisos: vec![permiso("SELECT", o.clone(), EstadoPermiso::Denegado)] };
        let mut despues = antes.clone();
        despues.permisos[0].estado = EstadoPermiso::Concedido;
        let v = diferencias(&antes, &despues, None);
        assert!(matches!(&v[..], [Cambio::Revocar { .. }, Cambio::Conceder { permiso, .. }] if permiso.estado == EstadoPermiso::Concedido));
        // De concedido a con delegación: solo conceder con delegación.
        let mut a = antes.clone();
        a.permisos[0].estado = EstadoPermiso::Concedido;
        let mut b = a.clone();
        b.permisos[0].estado = EstadoPermiso::ConDelegacion;
        assert!(matches!(&diferencias(&a, &b, None)[..], [Cambio::Conceder { .. }]));
    }

    #[test]
    fn delegacion_por_nivel_en_mysql() {
        let b = AmbitoPermiso::Base("tienda".into());
        let antes = DetalleCuenta {
            cuenta: Cuenta { nombre: "a".into(), host: Some("%".into()), ..Default::default() },
            permisos: vec![permiso("SELECT", b.clone(), EstadoPermiso::Concedido), permiso("INSERT", b.clone(), EstadoPermiso::Concedido)],
        };
        // Dar la delegación a uno la da a todos los del nivel.
        let mut d1 = antes.clone();
        d1.permisos[0].estado = EstadoPermiso::ConDelegacion;
        let v = diferencias_en(Dialecto::MariaDb, &antes, &d1, None);
        assert_eq!(v.iter().filter(|c| matches!(c, Cambio::Conceder { permiso, .. } if permiso.estado == EstadoPermiso::ConDelegacion)).count(), 2);
        // En PostgreSQL no.
        assert_eq!(diferencias_en(Dialecto::Postgres, &antes, &d1, None).len(), 1);
        // Quitarla a uno la quita a todos, una sola vez.
        let mut todo = antes.clone();
        for p in &mut todo.permisos {
            p.estado = EstadoPermiso::ConDelegacion;
        }
        let mut d2 = todo.clone();
        d2.permisos[1].estado = EstadoPermiso::Concedido;
        let v = diferencias_en(Dialecto::MySql, &todo, &d2, None);
        assert!(matches!(&v[..], [Cambio::QuitarDelegacion { .. }]), "{v:?}");
        // Revocar todos los delegables quita también la delegación del nivel.
        let mut d3 = todo.clone();
        d3.permisos.clear();
        let v = diferencias_en(Dialecto::MySql, &todo, &d3, None);
        assert_eq!(v.iter().filter(|c| matches!(c, Cambio::Revocar { .. })).count(), 2);
        assert_eq!(v.iter().filter(|c| matches!(c, Cambio::QuitarDelegacion { .. })).count(), 1);
    }

    #[test]
    fn quitar_clave_caducada_va_antes_de_los_atributos() {
        let mut antes = DetalleCuenta { cuenta: cuenta("x"), permisos: vec![] };
        antes.cuenta.atributos = vec![Atributo::PoliticaClaves, Atributo::CaducidadClaves, Atributo::ClaveCaducada];
        let mut despues = antes.clone();
        despues.cuenta.atributos.clear();
        let v = diferencias(&antes, &despues, Some("n"));
        // Con la política quitada a la vez: una sola sentencia.
        assert!(matches!(&v[..], [Cambio::CambiarClaveSinPolitica { cuenta, .. }] if !cuenta.tiene(Atributo::ClaveCaducada)), "{v:?}");
        assert_eq!(
            sql_cambios(Dialecto::SqlServer, &v).unwrap(),
            "ALTER LOGIN [x] WITH PASSWORD = 'n', CHECK_EXPIRATION = OFF, CHECK_POLICY = OFF;\n"
        );
        // Quitando solo «Contraseña caducada»: la contraseña va primero.
        despues.cuenta.atributos = vec![Atributo::PoliticaClaves];
        let v = diferencias(&antes, &despues, Some("n"));
        assert!(matches!(&v[0], Cambio::CambiarClave { .. }), "{v:?}");
        assert!(matches!(&v[1], Cambio::Atributo { atributo: Atributo::CaducidadClaves, activo: false, .. }));
    }

    #[test]
    fn crear_con_todo() {
        let nueva = DetalleCuenta {
            cuenta: Cuenta { nombre: "luis".into(), miembro_de: vec!["r".into()], ..Default::default() },
            permisos: vec![permiso("SELECT", AmbitoPermiso::Servidor, EstadoPermiso::Concedido)],
        };
        let v = cambios_crear(&nueva, Some("x"));
        assert!(matches!(&v[0], Cambio::Crear { cuenta, clave: Some(c) } if cuenta.miembro_de.is_empty() && c == "x"));
        assert!(matches!(&v[1], Cambio::AnadirARol { rol, .. } if rol == "r"));
        assert!(matches!(&v[2], Cambio::Conceder { .. }));
    }

    #[test]
    fn duplicar_cuenta() {
        let origen = DetalleCuenta {
            cuenta: Cuenta {
                nombre: "ana".into(),
                host: Some("192.168.1.%".into()),
                atributos: vec![Atributo::Bloqueada],
                limite_conexiones: Some(5),
                miembro_de: vec!["lectores".into()],
                de_sistema: true,
                ..Default::default()
            },
            permisos: vec![
                permiso("SELECT", AmbitoPermiso::Base("ventas".into()), EstadoPermiso::ConDelegacion),
                permiso("RELOAD", AmbitoPermiso::Servidor, EstadoPermiso::Concedido),
            ],
        };
        assert!(se_puede_duplicar(&origen.cuenta));
        assert!(!se_puede_duplicar(&Cuenta { tipo: TipoCuenta::RolFijo, ..Default::default() }));
        let mut copia = duplicado(&origen);
        assert!(copia.cuenta.nombre.is_empty() && !copia.cuenta.de_sistema && copia.cuenta.usuario_en_base.is_none());
        assert_eq!(copia.cuenta.host.as_deref(), Some("192.168.1.%"));
        assert_eq!(copia.permisos, origen.permisos);
        copia.cuenta.nombre = "eva".into();
        for d in [Dialecto::MySql, Dialecto::MariaDb] {
            let sql = sql_cambios(d, &cambios_crear(&copia, Some("x"))).unwrap();
            assert!(sql.contains("CREATE USER `eva`@`192.168.1.%` IDENTIFIED BY 'x' WITH MAX_USER_CONNECTIONS 5 ACCOUNT LOCK"), "{sql}");
            assert!(sql.contains("GRANT `lectores`") && sql.contains("TO `eva`@`192.168.1.%`;"), "{sql}");
            assert!(sql.contains("GRANT SELECT ON `ventas`.* TO `eva`@`192.168.1.%` WITH GRANT OPTION"), "{sql}");
            assert!(sql.contains("GRANT RELOAD ON *.* TO `eva`@`192.168.1.%`"), "{sql}");
            assert!(!sql.contains("`ana`"), "{sql}");
        }
        let sqlserver = duplicado(&DetalleCuenta { cuenta: Cuenta { nombre: "ana".into(), usuario_en_base: Some("ana".into()), ..Default::default() }, permisos: vec![] });
        assert_eq!(sqlserver.cuenta.usuario_en_base.as_deref(), Some(""));
    }

    #[test]
    fn utilidades() {
        assert!(es_verdadero("Y") && es_verdadero("t") && es_verdadero("1") && !es_verdadero("N") && !es_verdadero("0"));
        assert!(validar_nombre(Dialecto::MySql, "").is_err());
        assert!(validar_nombre(Dialecto::MySql, " a").is_err());
        assert!(validar_nombre(Dialecto::MySql, &"x".repeat(33)).is_err());
        assert!(validar_nombre(Dialecto::Postgres, "ana").is_ok());
        assert_eq!(id_cuenta(&Cuenta { nombre: "a".into(), host: Some("%".into()), ..Default::default() }), "a@%");
        assert!(!admite(Dialecto::Sqlite) && consultas_cuentas(Dialecto::Sqlite, None).is_err());
        let c = Conjunto { columnas: vec!["Nombre".into(), "bloqueada".into()], filas: vec![vec![Some("x".into()), Some("Y".into())]] };
        assert_eq!(c.valor(&c.filas[0], "nombre"), Some("x"));
        assert!(c.si(&c.filas[0], "BLOQUEADA"));
    }
}
