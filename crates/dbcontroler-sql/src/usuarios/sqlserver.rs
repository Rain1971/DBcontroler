//! Inicios de sesión, usuarios de base, roles y permisos de SQL Server
//! (2012 en adelante).
//!
//! Una [`Cuenta`] es uno de estos principales:
//!
//! * Un inicio de sesión (`sys.server_principals`, tipos `S`, `U`, `G`,
//!   `E` y `X`), con su usuario en la base de trabajo en
//!   [`Cuenta::usuario_en_base`] si lo tiene (el de mismo `sid`).
//! * Un rol de servidor (tipo `R`): fijo (`sysadmin`, `public`…) o de
//!   usuario (`CREATE SERVER ROLE`).
//! * Un rol de la base de trabajo (`sys.database_principals`, tipo `R`):
//!   fijo (`db_owner`, `public`…) o de usuario (`CREATE ROLE`).
//! * Un usuario de la base sin inicio de sesión: usuario contenido,
//!   `WITHOUT LOGIN`, huérfano o interno (`dbo`, `guest`, `sys`…).
//!
//! La clase de principal se deduce de [`Cuenta::autenticacion`], que al
//! leer lleva el `type_desc` del inicio de sesión (`SQL_LOGIN`,
//! `WINDOWS_LOGIN`, `WINDOWS_GROUP`, `EXTERNAL_LOGIN`, `EXTERNAL_GROUP`) o
//! una de estas marcas: `SERVER_ROLE` (rol de servidor), `DATABASE_ROLE`
//! (rol de la base) y `DATABASE_USER` (usuario de la base sin inicio de
//! sesión). En una cuenta nueva sin `autenticacion`, un `Rol` es de la base
//! (lo habitual, y lo que dice [`TipoCuenta::Rol`]), un `RolFijo` es de
//! servidor, un `Usuario` es un inicio de sesión de SQL Server y un `Grupo`,
//! un grupo de Windows. Para crear un rol de servidor hay que poner
//! `autenticacion = SERVER_ROLE`.
//!
//! Los permisos de servidor son del inicio de sesión (o del rol de
//! servidor); los de base, esquema y objeto, de su usuario en la base de
//! trabajo (o del rol o usuario de la base). Las sentencias de base se
//! ejecutan en la base de trabajo, que es donde la interfaz las lanza.

use super::*;

const D: Dialecto = Dialecto::SqlServer;

/// Marca de [`Cuenta::autenticacion`] de los roles de servidor (es su
/// `type_desc`).
const ROL_SERVIDOR: &str = "SERVER_ROLE";
/// Marca de los roles de la base (es su `type_desc`).
const ROL_BASE: &str = "DATABASE_ROLE";
/// Marca de los usuarios de la base que no tienen inicio de sesión.
const USUARIO_BASE: &str = "DATABASE_USER";

/// Usuarios internos que tiene toda base de datos.
const USUARIOS_INTERNOS: [&str; 4] = ["dbo", "guest", "INFORMATION_SCHEMA", "sys"];

/// Clase de principal que representa una cuenta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clase {
    InicioSesion,
    RolServidor,
    UsuarioBase,
    RolBase,
}

fn clase(c: &Cuenta) -> Clase {
    let aut = c.autenticacion.as_deref().unwrap_or("").trim();
    match c.tipo {
        TipoCuenta::Rol | TipoCuenta::RolFijo => {
            if aut.eq_ignore_ascii_case(ROL_SERVIDOR) {
                Clase::RolServidor
            } else if aut.eq_ignore_ascii_case(ROL_BASE) {
                Clase::RolBase
            } else if c.tipo == TipoCuenta::RolFijo {
                Clase::RolServidor
            } else {
                Clase::RolBase
            }
        }
        TipoCuenta::Usuario | TipoCuenta::Grupo => {
            if aut.eq_ignore_ascii_case(USUARIO_BASE) {
                Clase::UsuarioBase
            } else {
                Clase::InicioSesion
            }
        }
    }
}

/// De dónde vienen las credenciales de un inicio de sesión.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origen {
    /// Contraseña guardada en SQL Server.
    Sql,
    /// Cuenta o grupo de Windows (`FROM WINDOWS`).
    Windows,
    /// Microsoft Entra (`FROM EXTERNAL PROVIDER`).
    Externo,
}

fn origen(c: &Cuenta) -> Option<Origen> {
    let aut = c.autenticacion.as_deref().unwrap_or("").trim().to_ascii_uppercase();
    match aut.as_str() {
        "" if c.tipo == TipoCuenta::Grupo => Some(Origen::Windows),
        "" | "SQL_LOGIN" => Some(Origen::Sql),
        "WINDOWS_LOGIN" | "WINDOWS_GROUP" => Some(Origen::Windows),
        "EXTERNAL_LOGIN" | "EXTERNAL_GROUP" => Some(Origen::Externo),
        _ => None,
    }
}

fn q(nombre: &str) -> String {
    D.citar(nombre)
}

fn invalido(texto: impl Into<String>) -> Error {
    Error::Invalido(texto.into())
}

fn no_soportado(operacion: impl Into<String>) -> Error {
    Error::NoSoportado { operacion: operacion.into(), dialecto: D }
}

/// Contraseña como literal. Va sin `N` si es ASCII; con caracteres de fuera
/// de ASCII la `N` hace falta para que no se pierdan al convertirlos a la
/// página de códigos de la base (el historial también oculta `N'…'`).
fn clave(texto: &str) -> String {
    D.literal_texto(texto)
}

/// Sentencia dentro de `master`. Los permisos de servidor solo se pueden
/// conceder, denegar o revocar con `master` como base actual, y la
/// interfaz trabaja en otra base: `sp_executesql` llamado con el nombre
/// de `master` ejecuta la sentencia en esa base sin cambiar la de la
/// sesión.
fn en_master(sentencia: &str) -> String {
    format!("EXEC master.sys.sp_executesql N'{}'", sentencia.replace('\'', "''"))
}

fn es_de_sistema_servidor(nombre: &str) -> bool {
    let n = nombre.to_ascii_uppercase();
    n.starts_with("##") || n.starts_with("NT SERVICE\\") || n.starts_with("NT AUTHORITY\\")
}

fn es_usuario_interno(nombre: &str) -> bool {
    USUARIOS_INTERNOS.iter().any(|u| u.eq_ignore_ascii_case(nombre))
}

pub(super) fn atributos() -> &'static [InfoAtributo] {
    &[
        InfoAtributo {
            atributo: Atributo::Entrar,
            etiqueta: "Puede iniciar sesión",
            explicacion: "Si se quita, el inicio de sesión queda deshabilitado (ALTER LOGIN … DISABLE) y no puede conectarse, aunque conserva sus permisos.",
            solo_usuarios: true,
        },
        InfoAtributo {
            atributo: Atributo::PoliticaClaves,
            etiqueta: "Aplicar la política de contraseñas",
            explicacion: "CHECK_POLICY: la contraseña debe cumplir la política de Windows (longitud, complejidad, bloqueo tras varios intentos fallidos). Solo en inicios de sesión de SQL Server.",
            solo_usuarios: true,
        },
        InfoAtributo {
            atributo: Atributo::CaducidadClaves,
            etiqueta: "La contraseña caduca",
            explicacion: "CHECK_EXPIRATION: la contraseña caduca según la política de Windows. Exige aplicar la política de contraseñas.",
            solo_usuarios: true,
        },
        InfoAtributo {
            atributo: Atributo::ClaveCaducada,
            etiqueta: "Debe cambiar la contraseña al entrar",
            explicacion: "MUST_CHANGE: al conectarse por primera vez tendrá que poner otra contraseña. Exige la política y la caducidad de contraseñas, y solo se puede marcar al crear el inicio de sesión.",
            solo_usuarios: true,
        },
    ]
}

/// Privilegios por ámbito. Algunos de servidor (`CONNECT ANY DATABASE`,
/// `IMPERSONATE ANY LOGIN`, `SELECT ALL USER SECURABLES`) son de SQL Server
/// 2014 en adelante.
pub(super) fn privilegios(ambito: &AmbitoPermiso) -> &'static [&'static str] {
    match ambito {
        AmbitoPermiso::Servidor => &[
            "CONTROL SERVER",
            "VIEW SERVER STATE",
            "VIEW ANY DATABASE",
            "VIEW ANY DEFINITION",
            "CONNECT SQL",
            "CONNECT ANY DATABASE",
            "SELECT ALL USER SECURABLES",
            "IMPERSONATE ANY LOGIN",
            "ALTER ANY LOGIN",
            "ALTER ANY SERVER ROLE",
            "ALTER ANY DATABASE",
            "CREATE ANY DATABASE",
            "ALTER ANY CONNECTION",
            "ALTER ANY CREDENTIAL",
            "ALTER ANY LINKED SERVER",
            "ALTER SERVER STATE",
            "ALTER SETTINGS",
            "ALTER TRACE",
            "ADMINISTER BULK OPERATIONS",
            "AUTHENTICATE SERVER",
            "SHUTDOWN",
        ],
        AmbitoPermiso::Base(_) => &[
            "CONNECT",
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "EXECUTE",
            "REFERENCES",
            "CREATE TABLE",
            "CREATE VIEW",
            "CREATE PROCEDURE",
            "CREATE FUNCTION",
            "CREATE SCHEMA",
            "CREATE ROLE",
            "CREATE TYPE",
            "BACKUP DATABASE",
            "BACKUP LOG",
            "VIEW DEFINITION",
            "VIEW DATABASE STATE",
            "SHOWPLAN",
            "ALTER ANY SCHEMA",
            "ALTER ANY USER",
            "ALTER ANY ROLE",
            "ALTER",
            "CONTROL",
        ],
        AmbitoPermiso::Esquema { .. } => {
            &["SELECT", "INSERT", "UPDATE", "DELETE", "EXECUTE", "REFERENCES", "ALTER", "CONTROL", "VIEW DEFINITION", "TAKE OWNERSHIP"]
        }
        AmbitoPermiso::TodasLasTablas { .. } => &[],
        AmbitoPermiso::Objeto { tipo, .. } => match tipo {
            TipoObjetoPermiso::Tabla | TipoObjetoPermiso::Vista => {
                &["SELECT", "INSERT", "UPDATE", "DELETE", "REFERENCES", "ALTER", "CONTROL", "VIEW DEFINITION", "TAKE OWNERSHIP"]
            }
            TipoObjetoPermiso::Rutina | TipoObjetoPermiso::Procedimiento => {
                &["EXECUTE", "ALTER", "CONTROL", "VIEW DEFINITION", "TAKE OWNERSHIP"]
            }
            TipoObjetoPermiso::Secuencia => &["UPDATE", "REFERENCES", "ALTER", "CONTROL", "VIEW DEFINITION", "TAKE OWNERSHIP"],
        },
    }
}

/// Inicios de sesión y roles de servidor, con el usuario de la base de
/// trabajo que tenga el mismo `sid`. El rol de servidor `public`
/// (`principal_id` 2) no figura como fijo, pero lo es.
const SQL_PRINCIPALES_SERVIDOR: &str = "SELECT sp.name AS nombre, sp.type AS tipo, sp.type_desc AS tipo_desc, \
sp.is_disabled AS deshabilitado, \
CASE WHEN sp.principal_id = 2 OR sp.is_fixed_role = 1 THEN 1 ELSE 0 END AS fijo, \
dp.name AS usuario_en_base \
FROM sys.server_principals AS sp \
LEFT JOIN sys.database_principals AS dp ON dp.sid = sp.sid AND sp.type <> 'R' AND dp.type IN ('S', 'U', 'G', 'E', 'X') \
WHERE sp.type IN ('S', 'U', 'G', 'R', 'E', 'X')";

const SQL_MIEMBROS_SERVIDOR: &str = "SELECT r.name AS rol, m.name AS miembro \
FROM sys.server_role_members AS srm \
JOIN sys.server_principals AS r ON r.principal_id = srm.role_principal_id \
JOIN sys.server_principals AS m ON m.principal_id = srm.member_principal_id";

/// Roles de la base de trabajo y usuarios sin inicio de sesión. Los roles
/// fijos de base tienen `principal_id` de 16384 a 16393 y `public`, 0; se
/// mira el número porque `is_fixed_role` no está en todas las versiones.
const SQL_PRINCIPALES_BASE: &str = "SELECT dp.name AS nombre, dp.type AS tipo, dp.type_desc AS tipo_desc, \
CASE WHEN dp.principal_id = 0 OR dp.principal_id BETWEEN 16384 AND 16399 THEN 1 ELSE 0 END AS fijo \
FROM sys.database_principals AS dp \
WHERE dp.type = 'R' OR (dp.type IN ('S', 'U', 'G', 'E', 'X') \
AND NOT EXISTS (SELECT 1 FROM sys.server_principals AS sp WHERE sp.sid = dp.sid))";

const SQL_MIEMBROS_BASE: &str = "SELECT r.name AS rol, m.name AS miembro \
FROM sys.database_role_members AS drm \
JOIN sys.database_principals AS r ON r.principal_id = drm.role_principal_id \
JOIN sys.database_principals AS m ON m.principal_id = drm.member_principal_id";

/// Opciones de contraseña de los inicios de sesión de SQL Server.
/// `LOGINPROPERTY` necesita permiso para ver el inicio de sesión.
const SQL_OPCIONES_CLAVE: &str = "SELECT name AS nombre, is_policy_checked AS politica, is_expiration_checked AS caducidad, \
CAST(LOGINPROPERTY(name, 'IsMustChange') AS int) AS debe_cambiar \
FROM sys.sql_logins";

/// Las consultas se lanzan ya dentro de la base de trabajo, así que
/// `sys.database_principals` es el de esa base y `base` no hace falta.
pub(super) fn consultas_cuentas(_base: Option<&str>) -> Vec<ConsultaLectura> {
    vec![
        ConsultaLectura { sql: SQL_PRINCIPALES_SERVIDOR.into(), opcional: false },
        ConsultaLectura { sql: SQL_MIEMBROS_SERVIDOR.into(), opcional: true },
        ConsultaLectura { sql: SQL_PRINCIPALES_BASE.into(), opcional: false },
        ConsultaLectura { sql: SQL_MIEMBROS_BASE.into(), opcional: true },
        ConsultaLectura { sql: SQL_OPCIONES_CLAVE.into(), opcional: true },
    ]
}

fn texto(c: &Conjunto, fila: &[Option<String>], columna: &str) -> Option<String> {
    c.valor(fila, columna).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// El nombre se toma tal cual: puede tener espacios significativos.
fn nombre(c: &Conjunto, fila: &[Option<String>], columna: &str) -> Option<String> {
    c.valor(fila, columna).filter(|v| !v.is_empty()).map(str::to_string)
}

pub(super) fn cuentas_desde(conjuntos: &[Option<Conjunto>]) -> Vec<Cuenta> {
    let conjunto = |i: usize| conjuntos.get(i).and_then(Option::as_ref);
    let mut cuentas: Vec<Cuenta> = Vec::new();

    if let Some(c) = conjunto(0) {
        for f in &c.filas {
            let Some(n) = nombre(c, f, "nombre") else { continue };
            let tipo = texto(c, f, "tipo").unwrap_or_default().to_ascii_uppercase();
            let fijo = c.si(f, "fijo");
            let (tipo_cuenta, aut) = match tipo.as_str() {
                "S" => (TipoCuenta::Usuario, "SQL_LOGIN"),
                "U" => (TipoCuenta::Usuario, "WINDOWS_LOGIN"),
                "G" => (TipoCuenta::Grupo, "WINDOWS_GROUP"),
                "E" => (TipoCuenta::Usuario, "EXTERNAL_LOGIN"),
                "X" => (TipoCuenta::Grupo, "EXTERNAL_GROUP"),
                "R" => (if fijo { TipoCuenta::RolFijo } else { TipoCuenta::Rol }, ROL_SERVIDOR),
                _ => continue,
            };
            let mut cuenta = Cuenta {
                nombre: n.clone(),
                tipo: tipo_cuenta,
                autenticacion: Some(aut.into()),
                de_sistema: es_de_sistema_servidor(&n) || tipo_cuenta == TipoCuenta::RolFijo,
                ..Default::default()
            };
            if tipo != "R" {
                cuenta.poner(Atributo::Entrar, !c.si(f, "deshabilitado"));
                cuenta.usuario_en_base = nombre(c, f, "usuario_en_base");
            }
            cuentas.push(cuenta);
        }
    }

    if let Some(c) = conjunto(2) {
        for f in &c.filas {
            let Some(n) = nombre(c, f, "nombre") else { continue };
            let tipo = texto(c, f, "tipo").unwrap_or_default().to_ascii_uppercase();
            let cuenta = match tipo.as_str() {
                "R" => {
                    let fijo = c.si(f, "fijo");
                    Cuenta {
                        nombre: n,
                        tipo: if fijo { TipoCuenta::RolFijo } else { TipoCuenta::Rol },
                        autenticacion: Some(ROL_BASE.into()),
                        de_sistema: fijo,
                        ..Default::default()
                    }
                }
                "S" | "U" | "G" | "E" | "X" => Cuenta {
                    nombre: n.clone(),
                    tipo: if matches!(tipo.as_str(), "G" | "X") { TipoCuenta::Grupo } else { TipoCuenta::Usuario },
                    autenticacion: Some(USUARIO_BASE.into()),
                    usuario_en_base: Some(n.clone()),
                    de_sistema: es_usuario_interno(&n) || es_de_sistema_servidor(&n),
                    ..Default::default()
                },
                _ => continue,
            };
            cuentas.push(cuenta);
        }
    }

    // Roles de servidor: sus miembros son inicios de sesión u otros roles de
    // servidor.
    if let Some(c) = conjunto(1) {
        for f in &c.filas {
            let (Some(rol), Some(miembro)) = (nombre(c, f, "rol"), nombre(c, f, "miembro")) else { continue };
            if let Some(cuenta) = cuentas.iter_mut().find(|x| x.nombre == miembro && matches!(clase(x), Clase::InicioSesion | Clase::RolServidor)) {
                cuenta.miembro_de.push(rol);
            }
        }
    }

    // Roles de la base: el miembro es un usuario o rol de la base, que se
    // busca por el usuario del inicio de sesión o por el propio nombre.
    if let Some(c) = conjunto(3) {
        for f in &c.filas {
            let (Some(rol), Some(miembro)) = (nombre(c, f, "rol"), nombre(c, f, "miembro")) else { continue };
            let cuenta = cuentas.iter_mut().find(|x| match clase(x) {
                Clase::InicioSesion => x.usuario_en_base.as_deref() == Some(miembro.as_str()),
                Clase::UsuarioBase | Clase::RolBase => x.nombre == miembro,
                Clase::RolServidor => false,
            });
            if let Some(cuenta) = cuenta {
                cuenta.roles_base.push(rol);
            }
        }
    }

    if let Some(c) = conjunto(4) {
        for f in &c.filas {
            let Some(n) = nombre(c, f, "nombre") else { continue };
            if let Some(cuenta) = cuentas.iter_mut().find(|x| x.nombre == n && clase(x) == Clase::InicioSesion) {
                cuenta.poner(Atributo::PoliticaClaves, c.si(f, "politica"));
                cuenta.poner(Atributo::CaducidadClaves, c.si(f, "caducidad"));
                cuenta.poner(Atributo::ClaveCaducada, c.si(f, "debe_cambiar"));
            }
        }
    }

    for c in &mut cuentas {
        c.miembro_de.sort_by_key(|r| r.to_lowercase());
        c.roles_base.sort_by_key(|r| r.to_lowercase());
    }
    cuentas
}

/// Nombre del principal de servidor que recibe los permisos de servidor.
fn principal_servidor(c: &Cuenta) -> Option<&str> {
    match clase(c) {
        Clase::InicioSesion | Clase::RolServidor => Some(&c.nombre),
        Clase::UsuarioBase | Clase::RolBase => None,
    }
}

/// Nombre del principal de la base de trabajo que recibe los permisos de
/// base, esquema y objeto.
fn principal_base(c: &Cuenta) -> Option<&str> {
    match clase(c) {
        Clase::InicioSesion => c.usuario_en_base.as_deref(),
        Clase::UsuarioBase | Clase::RolBase => Some(&c.nombre),
        Clase::RolServidor => None,
    }
}

pub(super) fn consultas_permisos(cuenta: &Cuenta, _base: Option<&str>) -> Vec<ConsultaLectura> {
    let mut v = Vec::new();
    if let Some(n) = principal_servidor(cuenta) {
        v.push(ConsultaLectura {
            sql: format!(
                "SELECT pe.permission_name AS privilegio, pe.state AS estado \
FROM sys.server_permissions AS pe \
JOIN sys.server_principals AS p ON p.principal_id = pe.grantee_principal_id \
WHERE pe.class = 100 AND p.name = {}",
                D.literal_texto(n)
            ),
            opcional: false,
        });
    }
    if let Some(n) = principal_base(cuenta) {
        v.push(ConsultaLectura {
            sql: format!(
                "SELECT DB_NAME() AS base, pe.class AS clase, pe.permission_name AS privilegio, pe.state AS estado, \
CASE pe.class WHEN 3 THEN s.name ELSE os.name END AS esquema, \
o.name AS objeto, o.type AS tipo_objeto, c.name AS columna \
FROM sys.database_permissions AS pe \
JOIN sys.database_principals AS p ON p.principal_id = pe.grantee_principal_id \
LEFT JOIN sys.schemas AS s ON pe.class = 3 AND s.schema_id = pe.major_id \
LEFT JOIN sys.objects AS o ON pe.class = 1 AND o.object_id = pe.major_id \
LEFT JOIN sys.schemas AS os ON os.schema_id = o.schema_id \
LEFT JOIN sys.columns AS c ON pe.class = 1 AND pe.minor_id > 0 AND c.object_id = pe.major_id AND c.column_id = pe.minor_id \
WHERE pe.class IN (0, 1, 3) AND p.name = {}",
                D.literal_texto(n)
            ),
            opcional: false,
        });
    }
    v
}

fn estado(v: &str) -> Option<EstadoPermiso> {
    match v.trim().to_ascii_uppercase().as_str() {
        "G" => Some(EstadoPermiso::Concedido),
        "W" => Some(EstadoPermiso::ConDelegacion),
        "D" => Some(EstadoPermiso::Denegado),
        _ => None,
    }
}

/// Tipo de objeto a partir de `sys.objects.type`. Los demás tipos (sinónimos,
/// colas…) se tratan como tablas: el SQL (`ON OBJECT::`) es el mismo.
fn tipo_objeto(t: &str) -> TipoObjetoPermiso {
    match t.trim().to_ascii_uppercase().as_str() {
        "V" => TipoObjetoPermiso::Vista,
        "P" | "PC" | "X" | "RF" => TipoObjetoPermiso::Procedimiento,
        "FN" | "IF" | "TF" | "FS" | "FT" | "AF" => TipoObjetoPermiso::Rutina,
        "SO" => TipoObjetoPermiso::Secuencia,
        _ => TipoObjetoPermiso::Tabla,
    }
}

/// `base` es la base de trabajo; si no se da, la que diga `DB_NAME()`. Los
/// esquemas y objetos llevan `base: None` porque siempre son de la base de
/// trabajo. Los permisos de columna del mismo privilegio y estado sobre el
/// mismo objeto se juntan en uno.
pub(super) fn permisos_desde(_cuenta: &Cuenta, base: Option<&str>, conjuntos: &[Option<Conjunto>]) -> Vec<Permiso> {
    let mut v: Vec<Permiso> = Vec::new();
    for c in conjuntos.iter().flatten() {
        let de_base = c.columna("clase").is_some();
        for f in &c.filas {
            let (Some(privilegio), Some(estado)) = (texto(c, f, "privilegio"), c.valor(f, "estado").and_then(estado)) else { continue };
            let privilegio = privilegio.to_ascii_uppercase();
            if !de_base {
                v.push(Permiso { privilegio, ambito: AmbitoPermiso::Servidor, estado, columnas: vec![] });
                continue;
            }
            let ambito = match texto(c, f, "clase").as_deref() {
                Some("0") => {
                    let Some(b) = base.map(str::to_string).or_else(|| nombre(c, f, "base")) else { continue };
                    AmbitoPermiso::Base(b)
                }
                Some("3") => {
                    let Some(esquema) = nombre(c, f, "esquema") else { continue };
                    AmbitoPermiso::Esquema { base: None, esquema }
                }
                Some("1") => {
                    let Some(objeto) = nombre(c, f, "objeto") else { continue };
                    AmbitoPermiso::Objeto {
                        base: None,
                        esquema: nombre(c, f, "esquema"),
                        nombre: objeto,
                        tipo: tipo_objeto(c.valor(f, "tipo_objeto").unwrap_or("")),
                    }
                }
                _ => continue,
            };
            match nombre(c, f, "columna") {
                Some(col) => {
                    let existente =
                        v.iter_mut().find(|p| !p.columnas.is_empty() && p.privilegio == privilegio && p.estado == estado && p.ambito == ambito);
                    match existente {
                        Some(p) => p.columnas.push(col),
                        None => v.push(Permiso { privilegio, ambito, estado, columnas: vec![col] }),
                    }
                }
                None => v.push(Permiso { privilegio, ambito, estado, columnas: vec![] }),
            }
        }
    }
    v
}

/// Privilegio normalizado (mayúsculas, un espacio entre palabras) y
/// comprobado: solo letras y espacios, porque va sin citar en el SQL.
fn privilegio(p: &str) -> Result<String> {
    let p = p.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
    if p.is_empty() || !p.chars().all(|c| c.is_ascii_alphabetic() || c == ' ') {
        return Err(invalido(format!("El privilegio «{p}» no es válido")));
    }
    Ok(p)
}

/// Lo que va entre el privilegio y `TO`/`FROM`: nada (servidor y base),
/// `ON SCHEMA::…` u `ON OBJECT::… (columnas)`.
fn sobre(permiso: &Permiso) -> Result<String> {
    if !permiso.columnas.is_empty() && !matches!(permiso.ambito, AmbitoPermiso::Objeto { .. }) {
        return Err(invalido("Solo se pueden dar permisos por columna sobre una tabla o vista"));
    }
    Ok(match &permiso.ambito {
        AmbitoPermiso::Servidor | AmbitoPermiso::Base(_) => String::new(),
        AmbitoPermiso::Esquema { esquema, .. } => format!(" ON SCHEMA::{}", q(esquema)),
        AmbitoPermiso::TodasLasTablas { .. } => {
            return Err(no_soportado("conceder sobre todas las tablas de un esquema (conceda el permiso sobre el esquema)"));
        }
        AmbitoPermiso::Objeto { esquema, nombre, .. } => {
            let mut s = String::from(" ON OBJECT::");
            if let Some(e) = esquema {
                s.push_str(&q(e));
                s.push('.');
            }
            s.push_str(&q(nombre));
            if !permiso.columnas.is_empty() {
                let cols: Vec<String> = permiso.columnas.iter().map(|c| q(c)).collect();
                s.push_str(&format!(" ({})", cols.join(", ")));
            }
            s
        }
    })
}

/// Qué se hace con un permiso.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Accion {
    Conceder,
    Revocar,
    QuitarDelegacion,
}

fn sql_permiso(cuenta: &Cuenta, permiso: &Permiso, accion: Accion) -> Result<Vec<String>> {
    let p = privilegio(&permiso.privilegio)?;
    let on = sobre(permiso)?;
    let servidor = permiso.ambito == AmbitoPermiso::Servidor;
    let quien = if servidor {
        principal_servidor(cuenta).ok_or_else(|| {
            invalido(format!("«{}» es de la base de trabajo: los permisos de servidor se dan a inicios de sesión y roles de servidor", cuenta.nombre))
        })?
    } else {
        match principal_base(cuenta) {
            Some(u) => u,
            None if clase(cuenta) == Clase::RolServidor => {
                return Err(invalido(format!("«{}» es un rol de servidor: solo puede tener permisos de servidor", cuenta.nombre)));
            }
            None => return Err(invalido(format!("«{}» no tiene usuario en esta base: primero cree su usuario en la base", cuenta.nombre))),
        }
    };
    let quien = q(quien);
    let s = match (accion, permiso.estado) {
        (Accion::Conceder, EstadoPermiso::Concedido) => format!("GRANT {p}{on} TO {quien}"),
        (Accion::Conceder, EstadoPermiso::ConDelegacion) => format!("GRANT {p}{on} TO {quien} WITH GRANT OPTION"),
        (Accion::Conceder, EstadoPermiso::Denegado) => format!("DENY {p}{on} TO {quien}"),
        // Quitar un permiso que se podía dar a otros exige CASCADE, que se lo
        // quita también a quienes lo recibieron de esta cuenta.
        (Accion::Revocar, EstadoPermiso::ConDelegacion) => format!("REVOKE {p}{on} FROM {quien} CASCADE"),
        (Accion::Revocar, _) => format!("REVOKE {p}{on} FROM {quien}"),
        (Accion::QuitarDelegacion, _) => format!("REVOKE GRANT OPTION FOR {p}{on} FROM {quien} CASCADE"),
    };
    Ok(vec![if servidor { en_master(&s) } else { s }])
}

fn exigir_inicio_sesion(c: &Cuenta, que: &str) -> Result<()> {
    if clase(c) == Clase::InicioSesion {
        Ok(())
    } else {
        Err(invalido(format!("«{}» no es un inicio de sesión: {que} solo se puede en inicios de sesión", c.nombre)))
    }
}

fn exigir_clave_sql(c: &Cuenta, que: &str) -> Result<()> {
    exigir_inicio_sesion(c, que)?;
    if origen(c) == Some(Origen::Sql) {
        Ok(())
    } else {
        Err(invalido(format!("«{}» no es un inicio de sesión de SQL Server: {que} solo se puede en inicios de sesión con contraseña", c.nombre)))
    }
}

fn crear(cuenta: &Cuenta, clave_nueva: Option<&str>) -> Result<Vec<String>> {
    let n = q(&cuenta.nombre);
    let mut v = Vec::new();
    match clase(cuenta) {
        Clase::InicioSesion => {
            match origen(cuenta) {
                Some(Origen::Sql) => {
                    let Some(c) = clave_nueva else {
                        return Err(invalido("Un inicio de sesión de SQL Server necesita contraseña"));
                    };
                    let politica = cuenta.tiene(Atributo::PoliticaClaves);
                    let caducidad = cuenta.tiene(Atributo::CaducidadClaves);
                    let cambiar = cuenta.tiene(Atributo::ClaveCaducada);
                    if caducidad && !politica {
                        return Err(invalido("Para que la contraseña caduque (CHECK_EXPIRATION) hay que aplicar la política de contraseñas (CHECK_POLICY)"));
                    }
                    if cambiar && !(politica && caducidad) {
                        return Err(invalido(
                            "Para obligar a cambiar la contraseña al entrar (MUST_CHANGE) hay que aplicar la política de contraseñas y su caducidad",
                        ));
                    }
                    let onoff = |b: bool| if b { "ON" } else { "OFF" };
                    v.push(format!(
                        "CREATE LOGIN {n} WITH PASSWORD = {}{}, CHECK_POLICY = {}, CHECK_EXPIRATION = {}",
                        clave(c),
                        if cambiar { " MUST_CHANGE" } else { "" },
                        onoff(politica),
                        onoff(caducidad)
                    ));
                }
                Some(o @ (Origen::Windows | Origen::Externo)) => {
                    if clave_nueva.is_some() {
                        return Err(invalido("Los inicios de sesión de Windows y de Microsoft Entra no llevan contraseña"));
                    }
                    let desde = if o == Origen::Windows { "WINDOWS" } else { "EXTERNAL PROVIDER" };
                    v.push(format!("CREATE LOGIN {n} FROM {desde}"));
                }
                None => {
                    return Err(no_soportado(format!(
                        "crear inicios de sesión de tipo {}",
                        cuenta.autenticacion.as_deref().unwrap_or_default()
                    )));
                }
            }
            if !cuenta.tiene(Atributo::Entrar) {
                v.push(format!("ALTER LOGIN {n} DISABLE"));
            }
            if let Some(u) = &cuenta.usuario_en_base {
                v.push(format!("CREATE USER {} FOR LOGIN {n}", q(u)));
            }
        }
        Clase::RolServidor if cuenta.tipo == TipoCuenta::RolFijo => {
            return Err(invalido("Los roles fijos de servidor ya existen: no se pueden crear"));
        }
        Clase::RolBase if cuenta.tipo == TipoCuenta::RolFijo => {
            return Err(invalido("Los roles fijos de la base ya existen: no se pueden crear"));
        }
        Clase::RolServidor => v.push(format!("CREATE SERVER ROLE {n}")),
        Clase::RolBase => v.push(format!("CREATE ROLE {n}")),
        Clase::UsuarioBase => {
            let u = q(cuenta.usuario_en_base.as_deref().unwrap_or(&cuenta.nombre));
            // Con contraseña es un usuario contenido: solo en bases con
            // CONTAINMENT = PARTIAL.
            match clave_nueva {
                Some(c) => v.push(format!("CREATE USER {u} WITH PASSWORD = {}", clave(c))),
                None => v.push(format!("CREATE USER {u} WITHOUT LOGIN")),
            }
        }
    }
    Ok(v)
}

fn borrar(cuenta: &Cuenta) -> Result<Vec<String>> {
    let n = q(&cuenta.nombre);
    Ok(match clase(cuenta) {
        _ if cuenta.tipo == TipoCuenta::RolFijo => return Err(invalido("Los roles fijos no se pueden borrar")),
        // Se borra también su usuario en la base de trabajo para no dejarlo
        // huérfano. `dbo` no se puede borrar: es el dueño de la base, y
        // entonces el propio DROP LOGIN falla con un mensaje claro.
        Clase::InicioSesion => {
            let mut v = Vec::new();
            if let Some(u) = cuenta.usuario_en_base.as_deref().filter(|u| !u.eq_ignore_ascii_case("dbo")) {
                v.push(format!("DROP USER {}", q(u)));
            }
            v.push(format!("DROP LOGIN {n}"));
            v
        }
        Clase::RolServidor => vec![format!("DROP SERVER ROLE {n}")],
        Clase::RolBase => vec![format!("DROP ROLE {n}")],
        Clase::UsuarioBase => {
            if es_usuario_interno(&cuenta.nombre) {
                return Err(invalido(format!("«{}» es un usuario interno de la base: no se puede borrar", cuenta.nombre)));
            }
            vec![format!("DROP USER {n}")]
        }
    })
}

fn renombrar(cuenta: &Cuenta, nuevo: &str) -> Result<Vec<String>> {
    if cuenta.tipo == TipoCuenta::RolFijo {
        return Err(invalido("Los roles fijos no se pueden renombrar"));
    }
    let (n, m) = (q(&cuenta.nombre), q(nuevo));
    Ok(match clase(cuenta) {
        Clase::InicioSesion => {
            let mut v = vec![format!("ALTER LOGIN {n} WITH NAME = {m}")];
            // Si su usuario en la base se llamaba igual, se renombra también.
            if let Some(u) = cuenta.usuario_en_base.as_deref().filter(|u| *u == cuenta.nombre) {
                v.push(format!("ALTER USER {} WITH NAME = {m}", q(u)));
            }
            v
        }
        Clase::RolServidor => vec![format!("ALTER SERVER ROLE {n} WITH NAME = {m}")],
        Clase::RolBase => vec![format!("ALTER ROLE {n} WITH NAME = {m}")],
        Clase::UsuarioBase => {
            if es_usuario_interno(&cuenta.nombre) {
                return Err(invalido(format!("«{}» es un usuario interno de la base: no se puede renombrar", cuenta.nombre)));
            }
            vec![format!("ALTER USER {n} WITH NAME = {m}")]
        }
    })
}

fn atributo(cuenta: &Cuenta, a: Atributo, activo: bool) -> Result<Vec<String>> {
    let n = q(&cuenta.nombre);
    match a {
        Atributo::Entrar => {
            exigir_inicio_sesion(cuenta, "deshabilitar o habilitar la entrada")?;
            Ok(vec![format!("ALTER LOGIN {n} {}", if activo { "ENABLE" } else { "DISABLE" })])
        }
        // CHECK_EXPIRATION exige CHECK_POLICY: al aplicar la caducidad se
        // aplica también la política y al quitar la política se quita
        // también la caducidad, en la misma sentencia para que el servidor
        // no la rechace por quedar a medias.
        Atributo::PoliticaClaves => {
            exigir_clave_sql(cuenta, "la política de contraseñas")?;
            Ok(vec![if activo {
                format!("ALTER LOGIN {n} WITH CHECK_POLICY = ON")
            } else {
                format!("ALTER LOGIN {n} WITH CHECK_EXPIRATION = OFF, CHECK_POLICY = OFF")
            }])
        }
        Atributo::CaducidadClaves => {
            exigir_clave_sql(cuenta, "la caducidad de la contraseña")?;
            Ok(vec![if activo {
                format!("ALTER LOGIN {n} WITH CHECK_POLICY = ON, CHECK_EXPIRATION = ON")
            } else {
                format!("ALTER LOGIN {n} WITH CHECK_EXPIRATION = OFF")
            }])
        }
        // MUST_CHANGE solo se pone o se quita junto con una contraseña nueva
        // (ALTER LOGIN … WITH PASSWORD = … MUST_CHANGE), y este cambio no la
        // lleva.
        Atributo::ClaveCaducada => {
            exigir_clave_sql(cuenta, "obligar a cambiar la contraseña")?;
            Err(invalido(if activo {
                "SQL Server solo obliga a cambiar la contraseña (MUST_CHANGE) al crear el inicio de sesión o al ponerle una contraseña nueva con esa opción"
            } else {
                "SQL Server solo quita la obligación de cambiar la contraseña cuando se pone una contraseña nueva"
            }))
        }
        Atributo::Superusuario => Err(no_soportado("el atributo de superusuario (añada la cuenta al rol de servidor sysadmin)")),
        Atributo::CrearBases => Err(no_soportado("el atributo de crear bases (conceda CREATE ANY DATABASE o el rol dbcreator)")),
        Atributo::CrearRoles => Err(no_soportado("el atributo de crear roles (conceda ALTER ANY ROLE o ALTER ANY SERVER ROLE)")),
        Atributo::Replicacion => Err(no_soportado("el atributo de replicación")),
        Atributo::SaltarSeguridadFilas => Err(no_soportado("el atributo de saltarse la seguridad por filas")),
        Atributo::Heredar => Err(no_soportado("el atributo de heredar permisos (los permisos de los roles siempre se heredan)")),
        Atributo::Bloqueada => Err(no_soportado("bloquear la cuenta (deshabilite el inicio de sesión)")),
    }
}

pub(super) fn sql_cambio(c: &Cambio) -> Result<Vec<String>> {
    match c {
        Cambio::Crear { cuenta, clave } => crear(cuenta, clave.as_deref()),
        Cambio::Borrar(cuenta) => borrar(cuenta),
        Cambio::Renombrar { cuenta, nuevo } => renombrar(cuenta, nuevo),
        Cambio::CambiarHost { .. } => Err(no_soportado("el equipo desde el que entra una cuenta")),
        // Contraseña nueva y, en la misma sentencia, sin política ni
        // caducidad: con MUST_CHANGE activo no se pueden quitar por separado
        // y la contraseña nueva no debe comprobarse con la política que se
        // está quitando.
        Cambio::CambiarClaveSinPolitica { cuenta, clave: c } => {
            exigir_clave_sql(cuenta, "cambiar la contraseña")?;
            Ok(vec![format!("ALTER LOGIN {} WITH PASSWORD = {}, CHECK_EXPIRATION = OFF, CHECK_POLICY = OFF", q(&cuenta.nombre), clave(c))])
        }
        Cambio::CambiarClave { cuenta, clave: c } => match clase(cuenta) {
            Clase::UsuarioBase => Ok(vec![format!("ALTER USER {} WITH PASSWORD = {}", q(&cuenta.nombre), clave(c))]),
            _ => {
                exigir_clave_sql(cuenta, "cambiar la contraseña")?;
                // La cuenta lleva los atributos finales: MUST_CHANGE si sigue
                // marcada «Contraseña caducada» (exige política y caducidad).
                let cambiar = if cuenta.tiene(Atributo::ClaveCaducada) {
                    if !(cuenta.tiene(Atributo::PoliticaClaves) && cuenta.tiene(Atributo::CaducidadClaves)) {
                        return Err(Error::Invalido(
                            "Para obligar a cambiar la contraseña (MUST_CHANGE) hay que activar también la política y la caducidad de contraseñas".into(),
                        ));
                    }
                    " MUST_CHANGE"
                } else {
                    ""
                };
                Ok(vec![format!("ALTER LOGIN {} WITH PASSWORD = {}{cambiar}", q(&cuenta.nombre), clave(c))])
            }
        },
        Cambio::Atributo { cuenta, atributo: a, activo } => atributo(cuenta, *a, *activo),
        Cambio::LimiteConexiones { .. } => Err(no_soportado("el límite de conexiones por cuenta")),
        Cambio::Caducidad { .. } => Err(no_soportado("la fecha de caducidad de una cuenta (use la caducidad de la contraseña)")),
        Cambio::Conceder { cuenta, permiso } => sql_permiso(cuenta, permiso, Accion::Conceder),
        Cambio::Revocar { cuenta, permiso } => sql_permiso(cuenta, permiso, Accion::Revocar),
        Cambio::QuitarDelegacion { cuenta, permiso } => sql_permiso(cuenta, permiso, Accion::QuitarDelegacion),
        Cambio::AnadirARol { cuenta, rol } | Cambio::QuitarDeRol { cuenta, rol } => {
            if !matches!(clase(cuenta), Clase::InicioSesion | Clase::RolServidor) {
                return Err(invalido(format!(
                    "«{}» es de la base de trabajo: los roles de servidor solo admiten inicios de sesión y otros roles de servidor",
                    cuenta.nombre
                )));
            }
            let accion = if matches!(c, Cambio::AnadirARol { .. }) { "ADD" } else { "DROP" };
            Ok(vec![format!("ALTER SERVER ROLE {} {accion} MEMBER {}", q(rol), q(&cuenta.nombre))])
        }
        Cambio::AnadirARolDeBase { cuenta, rol } | Cambio::QuitarDeRolDeBase { cuenta, rol } => {
            let Some(u) = principal_base(cuenta) else {
                return Err(if clase(cuenta) == Clase::RolServidor {
                    invalido(format!("«{}» es un rol de servidor: no puede ser miembro de un rol de la base", cuenta.nombre))
                } else {
                    invalido(format!("«{}» no tiene usuario en esta base: primero cree su usuario en la base", cuenta.nombre))
                });
            };
            let accion = if matches!(c, Cambio::AnadirARolDeBase { .. }) { "ADD" } else { "DROP" };
            Ok(vec![format!("ALTER ROLE {} {accion} MEMBER {}", q(rol), q(u))])
        }
        Cambio::CrearUsuarioEnBase { cuenta, usuario } => {
            exigir_inicio_sesion(cuenta, "crear su usuario en la base")?;
            Ok(vec![format!("CREATE USER {} FOR LOGIN {}", q(usuario), q(&cuenta.nombre))])
        }
        Cambio::BorrarUsuarioEnBase { cuenta } => {
            exigir_inicio_sesion(cuenta, "quitar su usuario de la base")?;
            match cuenta.usuario_en_base.as_deref() {
                Some(u) if u.eq_ignore_ascii_case("dbo") => {
                    Err(invalido(format!("«{}» es el dueño de la base (dbo): su usuario no se puede quitar", cuenta.nombre)))
                }
                Some(u) => Ok(vec![format!("DROP USER {}", q(u))]),
                None => Err(invalido(format!("«{}» no tiene usuario en esta base", cuenta.nombre))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql(c: Cambio) -> Vec<String> {
        sql_cambio(&c).unwrap_or_else(|e| panic!("{c:?}: {e}"))
    }

    fn error(c: Cambio) -> String {
        match sql_cambio(&c) {
            Ok(v) => panic!("se esperaba un error y se obtuvo {v:?}"),
            Err(e) => e.to_string(),
        }
    }

    fn login(n: &str) -> Cuenta {
        Cuenta { nombre: n.into(), autenticacion: Some("SQL_LOGIN".into()), atributos: vec![Atributo::Entrar], ..Default::default() }
    }

    fn login_con_usuario(n: &str, u: &str) -> Cuenta {
        Cuenta { usuario_en_base: Some(u.into()), ..login(n) }
    }

    fn rol_servidor(n: &str) -> Cuenta {
        Cuenta { nombre: n.into(), tipo: TipoCuenta::Rol, autenticacion: Some(ROL_SERVIDOR.into()), ..Default::default() }
    }

    fn rol_base(n: &str) -> Cuenta {
        Cuenta { nombre: n.into(), tipo: TipoCuenta::Rol, ..Default::default() }
    }

    fn usuario_base(n: &str) -> Cuenta {
        Cuenta { nombre: n.into(), autenticacion: Some(USUARIO_BASE.into()), usuario_en_base: Some(n.into()), ..Default::default() }
    }

    fn permiso(p: &str, ambito: AmbitoPermiso, estado: EstadoPermiso) -> Permiso {
        Permiso { privilegio: p.into(), ambito, estado, columnas: vec![] }
    }

    fn tabla(e: &str, t: &str) -> AmbitoPermiso {
        AmbitoPermiso::Objeto { base: None, esquema: Some(e.into()), nombre: t.into(), tipo: TipoObjetoPermiso::Tabla }
    }

    fn conjunto(columnas: &[&str], filas: &[&[Option<&str>]]) -> Option<Conjunto> {
        Some(Conjunto {
            columnas: columnas.iter().map(|c| c.to_string()).collect(),
            filas: filas.iter().map(|f| f.iter().map(|v| v.map(str::to_string)).collect()).collect(),
        })
    }

    #[test]
    fn clases() {
        assert_eq!(clase(&login("a")), Clase::InicioSesion);
        assert_eq!(clase(&Cuenta { nombre: "a".into(), ..Default::default() }), Clase::InicioSesion);
        assert_eq!(clase(&rol_servidor("r")), Clase::RolServidor);
        assert_eq!(clase(&rol_base("r")), Clase::RolBase);
        assert_eq!(clase(&Cuenta { tipo: TipoCuenta::RolFijo, ..Default::default() }), Clase::RolServidor);
        assert_eq!(clase(&Cuenta { tipo: TipoCuenta::RolFijo, autenticacion: Some(ROL_BASE.into()), ..Default::default() }), Clase::RolBase);
        assert_eq!(clase(&usuario_base("u")), Clase::UsuarioBase);
        assert_eq!(origen(&Cuenta { tipo: TipoCuenta::Grupo, ..Default::default() }), Some(Origen::Windows));
        assert_eq!(origen(&login("a")), Some(Origen::Sql));
        assert_eq!(origen(&Cuenta { autenticacion: Some("CERTIFICATE_MAPPED_LOGIN".into()), ..Default::default() }), None);
    }

    #[test]
    fn privilegios_por_ambito() {
        assert!(privilegios(&AmbitoPermiso::Servidor).contains(&"VIEW SERVER STATE"));
        assert!(privilegios(&AmbitoPermiso::Base("b".into())).contains(&"CREATE TABLE"));
        assert!(privilegios(&AmbitoPermiso::Esquema { base: None, esquema: "dbo".into() }).contains(&"TAKE OWNERSHIP"));
        assert!(privilegios(&tabla("dbo", "t")).contains(&"REFERENCES"));
        let rutina = AmbitoPermiso::Objeto { base: None, esquema: None, nombre: "p".into(), tipo: TipoObjetoPermiso::Procedimiento };
        assert!(privilegios(&rutina).contains(&"EXECUTE") && !privilegios(&rutina).contains(&"SELECT"));
        assert!(privilegios(&AmbitoPermiso::TodasLasTablas { esquema: "dbo".into() }).is_empty());
        assert_eq!(atributos().len(), 4);
        // Todos los privilegios pasan la comprobación del SQL.
        for a in [AmbitoPermiso::Servidor, AmbitoPermiso::Base("b".into()), tabla("s", "t"), rutina] {
            for p in privilegios(&a) {
                assert_eq!(privilegio(p).unwrap(), *p);
            }
        }
    }

    #[test]
    fn crear_inicio_de_sesion() {
        let mut c = login_con_usuario("ana", "ana");
        c.atributos = vec![Atributo::Entrar, Atributo::PoliticaClaves, Atributo::CaducidadClaves, Atributo::ClaveCaducada];
        assert_eq!(
            sql(Cambio::Crear { cuenta: c.clone(), clave: Some("Ab'c1".into()) }),
            [
                "CREATE LOGIN [ana] WITH PASSWORD = 'Ab''c1' MUST_CHANGE, CHECK_POLICY = ON, CHECK_EXPIRATION = ON",
                "CREATE USER [ana] FOR LOGIN [ana]",
            ]
        );
        // Sin entrar, sin política, sin usuario en la base; nombre con ].
        let c = Cuenta { nombre: "x]y".into(), ..Default::default() };
        assert_eq!(
            sql(Cambio::Crear { cuenta: c, clave: Some("clave".into()) }),
            ["CREATE LOGIN [x]]y] WITH PASSWORD = 'clave', CHECK_POLICY = OFF, CHECK_EXPIRATION = OFF", "ALTER LOGIN [x]]y] DISABLE"]
        );
        // Contraseña con caracteres de fuera de ASCII: con N.
        let v = sql(Cambio::Crear { cuenta: login("ñ"), clave: Some("año".into()) });
        assert_eq!(v[0], "CREATE LOGIN [ñ] WITH PASSWORD = N'año', CHECK_POLICY = OFF, CHECK_EXPIRATION = OFF");
    }

    #[test]
    fn crear_inicio_de_sesion_errores() {
        assert!(error(Cambio::Crear { cuenta: login("a"), clave: None }).contains("necesita contraseña"));
        let mut c = login("a");
        c.atributos = vec![Atributo::CaducidadClaves];
        assert!(error(Cambio::Crear { cuenta: c.clone(), clave: Some("x".into()) }).contains("CHECK_POLICY"));
        c.atributos = vec![Atributo::PoliticaClaves, Atributo::ClaveCaducada];
        assert!(error(Cambio::Crear { cuenta: c, clave: Some("x".into()) }).contains("MUST_CHANGE"));
        let w = Cuenta { nombre: "DOM\\ana".into(), autenticacion: Some("WINDOWS_LOGIN".into()), ..Default::default() };
        assert!(error(Cambio::Crear { cuenta: w, clave: Some("x".into()) }).contains("no llevan contraseña"));
        let raro = Cuenta { nombre: "c".into(), autenticacion: Some("CERTIFICATE_MAPPED_LOGIN".into()), ..Default::default() };
        assert!(matches!(sql_cambio(&Cambio::Crear { cuenta: raro, clave: None }), Err(Error::NoSoportado { .. })));
    }

    #[test]
    fn crear_windows_roles_y_usuarios() {
        let w = Cuenta {
            nombre: "DOM\\ana".into(),
            autenticacion: Some("WINDOWS_LOGIN".into()),
            atributos: vec![Atributo::Entrar, Atributo::PoliticaClaves],
            usuario_en_base: Some("ana".into()),
            ..Default::default()
        };
        assert_eq!(sql(Cambio::Crear { cuenta: w, clave: None }), ["CREATE LOGIN [DOM\\ana] FROM WINDOWS", "CREATE USER [ana] FOR LOGIN [DOM\\ana]"]);
        let g = Cuenta { nombre: "DOM\\Ventas".into(), tipo: TipoCuenta::Grupo, atributos: vec![Atributo::Entrar], ..Default::default() };
        assert_eq!(sql(Cambio::Crear { cuenta: g, clave: None }), ["CREATE LOGIN [DOM\\Ventas] FROM WINDOWS"]);
        let e = Cuenta { nombre: "ana@ejemplo.org".into(), autenticacion: Some("EXTERNAL_LOGIN".into()), atributos: vec![Atributo::Entrar], ..Default::default() };
        assert_eq!(sql(Cambio::Crear { cuenta: e, clave: None }), ["CREATE LOGIN [ana@ejemplo.org] FROM EXTERNAL PROVIDER"]);
        assert_eq!(sql(Cambio::Crear { cuenta: rol_base("lectores"), clave: None }), ["CREATE ROLE [lectores]"]);
        assert_eq!(sql(Cambio::Crear { cuenta: rol_servidor("auditores"), clave: None }), ["CREATE SERVER ROLE [auditores]"]);
        assert_eq!(sql(Cambio::Crear { cuenta: usuario_base("app"), clave: None }), ["CREATE USER [app] WITHOUT LOGIN"]);
        assert_eq!(sql(Cambio::Crear { cuenta: usuario_base("app"), clave: Some("x'y".into()) }), ["CREATE USER [app] WITH PASSWORD = 'x''y'"]);
        let fijo = Cuenta { nombre: "sysadmin".into(), tipo: TipoCuenta::RolFijo, ..Default::default() };
        assert!(error(Cambio::Crear { cuenta: fijo, clave: None }).contains("no se pueden crear"));
        let fijo_base = Cuenta { nombre: "db_owner".into(), tipo: TipoCuenta::RolFijo, autenticacion: Some(ROL_BASE.into()), ..Default::default() };
        assert!(error(Cambio::Crear { cuenta: fijo_base, clave: None }).contains("no se pueden crear"));
    }

    #[test]
    fn borrar() {
        assert_eq!(sql(Cambio::Borrar(login_con_usuario("ana", "ana_u"))), ["DROP USER [ana_u]", "DROP LOGIN [ana]"]);
        assert_eq!(sql(Cambio::Borrar(login("ana"))), ["DROP LOGIN [ana]"]);
        assert_eq!(sql(Cambio::Borrar(login_con_usuario("dueño", "dbo"))), ["DROP LOGIN [dueño]"]);
        assert_eq!(sql(Cambio::Borrar(rol_servidor("r]"))), ["DROP SERVER ROLE [r]]]"]);
        assert_eq!(sql(Cambio::Borrar(rol_base("r"))), ["DROP ROLE [r]"]);
        assert_eq!(sql(Cambio::Borrar(usuario_base("o'neil"))), ["DROP USER [o'neil]"]);
        assert!(error(Cambio::Borrar(usuario_base("guest"))).contains("interno"));
        assert!(error(Cambio::Borrar(Cuenta { nombre: "sysadmin".into(), tipo: TipoCuenta::RolFijo, ..Default::default() })).contains("fijos"));
    }

    #[test]
    fn renombrar() {
        assert_eq!(
            sql(Cambio::Renombrar { cuenta: login_con_usuario("ana", "ana"), nuevo: "ana]2".into() }),
            ["ALTER LOGIN [ana] WITH NAME = [ana]]2]", "ALTER USER [ana] WITH NAME = [ana]]2]"]
        );
        assert_eq!(sql(Cambio::Renombrar { cuenta: login_con_usuario("ana", "otra"), nuevo: "b".into() }), ["ALTER LOGIN [ana] WITH NAME = [b]"]);
        assert_eq!(sql(Cambio::Renombrar { cuenta: rol_servidor("r"), nuevo: "s".into() }), ["ALTER SERVER ROLE [r] WITH NAME = [s]"]);
        assert_eq!(sql(Cambio::Renombrar { cuenta: rol_base("r"), nuevo: "s".into() }), ["ALTER ROLE [r] WITH NAME = [s]"]);
        assert_eq!(sql(Cambio::Renombrar { cuenta: usuario_base("u"), nuevo: "v".into() }), ["ALTER USER [u] WITH NAME = [v]"]);
        assert!(error(Cambio::Renombrar { cuenta: usuario_base("dbo"), nuevo: "x".into() }).contains("interno"));
        let fijo = Cuenta { nombre: "public".into(), tipo: TipoCuenta::RolFijo, ..Default::default() };
        assert!(error(Cambio::Renombrar { cuenta: fijo, nuevo: "x".into() }).contains("fijos"));
    }

    #[test]
    fn claves_y_atributos() {
        assert_eq!(sql(Cambio::CambiarClave { cuenta: login("ana"), clave: "n'ueva".into() }), ["ALTER LOGIN [ana] WITH PASSWORD = 'n''ueva'"]);
        let mut caducada = login("ana");
        caducada.atributos = vec![Atributo::PoliticaClaves, Atributo::CaducidadClaves, Atributo::ClaveCaducada];
        assert_eq!(sql(Cambio::CambiarClave { cuenta: caducada.clone(), clave: "x".into() }), ["ALTER LOGIN [ana] WITH PASSWORD = 'x' MUST_CHANGE"]);
        caducada.atributos = vec![Atributo::ClaveCaducada];
        assert!(error(Cambio::CambiarClave { cuenta: caducada, clave: "x".into() }).contains("MUST_CHANGE"));
        assert_eq!(sql(Cambio::CambiarClave { cuenta: usuario_base("app"), clave: "x".into() }), ["ALTER USER [app] WITH PASSWORD = 'x'"]);
        let w = Cuenta { nombre: "DOM\\a".into(), autenticacion: Some("WINDOWS_LOGIN".into()), ..Default::default() };
        assert!(error(Cambio::CambiarClave { cuenta: w.clone(), clave: "x".into() }).contains("no es un inicio de sesión de SQL Server"));
        assert!(error(Cambio::CambiarClave { cuenta: rol_base("r"), clave: "x".into() }).contains("no es un inicio de sesión"));

        let at = |cuenta: Cuenta, atributo, activo| Cambio::Atributo { cuenta, atributo, activo };
        assert_eq!(sql(at(login("a"), Atributo::Entrar, false)), ["ALTER LOGIN [a] DISABLE"]);
        assert_eq!(sql(at(w.clone(), Atributo::Entrar, true)), ["ALTER LOGIN [DOM\\a] ENABLE"]);
        assert_eq!(sql(at(login("a"), Atributo::PoliticaClaves, true)), ["ALTER LOGIN [a] WITH CHECK_POLICY = ON"]);
        assert_eq!(sql(at(login("a"), Atributo::PoliticaClaves, false)), ["ALTER LOGIN [a] WITH CHECK_EXPIRATION = OFF, CHECK_POLICY = OFF"]);
        assert_eq!(sql(at(login("a"), Atributo::CaducidadClaves, true)), ["ALTER LOGIN [a] WITH CHECK_POLICY = ON, CHECK_EXPIRATION = ON"]);
        assert_eq!(sql(at(login("a"), Atributo::CaducidadClaves, false)), ["ALTER LOGIN [a] WITH CHECK_EXPIRATION = OFF"]);
        assert!(error(at(login("a"), Atributo::ClaveCaducada, true)).contains("MUST_CHANGE"));
        assert!(error(at(login("a"), Atributo::ClaveCaducada, false)).contains("contraseña nueva"));
        assert!(error(at(w, Atributo::PoliticaClaves, true)).contains("SQL Server"));
        assert!(error(at(rol_base("r"), Atributo::Entrar, true)).contains("no es un inicio de sesión"));
        assert!(matches!(sql_cambio(&at(login("a"), Atributo::Superusuario, true)), Err(Error::NoSoportado { .. })));
        assert!(matches!(sql_cambio(&at(login("a"), Atributo::Bloqueada, true)), Err(Error::NoSoportado { .. })));
    }

    #[test]
    fn cambios_que_no_existen() {
        assert!(error(Cambio::CambiarHost { cuenta: login("a"), nuevo: "%".into() }).contains("no está disponible en SQL Server"));
        assert!(error(Cambio::LimiteConexiones { cuenta: login("a"), limite: Some(3) }).contains("límite de conexiones"));
        assert!(error(Cambio::Caducidad { cuenta: login("a"), hasta: None }).contains("caducidad"));
    }

    #[test]
    fn roles() {
        assert_eq!(sql(Cambio::AnadirARol { cuenta: login("a]b"), rol: "sysadmin".into() }), ["ALTER SERVER ROLE [sysadmin] ADD MEMBER [a]]b]"]);
        assert_eq!(sql(Cambio::QuitarDeRol { cuenta: rol_servidor("r"), rol: "s".into() }), ["ALTER SERVER ROLE [s] DROP MEMBER [r]"]);
        assert!(error(Cambio::AnadirARol { cuenta: rol_base("r"), rol: "s".into() }).contains("roles de servidor"));
        assert_eq!(sql(Cambio::AnadirARolDeBase { cuenta: login_con_usuario("ana", "ana_u"), rol: "db_datareader".into() }), [
            "ALTER ROLE [db_datareader] ADD MEMBER [ana_u]"
        ]);
        assert_eq!(sql(Cambio::QuitarDeRolDeBase { cuenta: rol_base("r"), rol: "s".into() }), ["ALTER ROLE [s] DROP MEMBER [r]"]);
        assert_eq!(sql(Cambio::AnadirARolDeBase { cuenta: usuario_base("app"), rol: "s".into() }), ["ALTER ROLE [s] ADD MEMBER [app]"]);
        assert!(error(Cambio::AnadirARolDeBase { cuenta: login("ana"), rol: "s".into() }).contains("primero cree su usuario en la base"));
        assert!(error(Cambio::AnadirARolDeBase { cuenta: rol_servidor("r"), rol: "s".into() }).contains("rol de servidor"));
    }

    #[test]
    fn usuario_en_base() {
        assert_eq!(sql(Cambio::CrearUsuarioEnBase { cuenta: login("ana"), usuario: "ana'u".into() }), ["CREATE USER [ana'u] FOR LOGIN [ana]"]);
        assert_eq!(sql(Cambio::BorrarUsuarioEnBase { cuenta: login_con_usuario("ana", "u") }), ["DROP USER [u]"]);
        assert!(error(Cambio::BorrarUsuarioEnBase { cuenta: login_con_usuario("sa", "dbo") }).contains("dbo"));
        assert!(error(Cambio::BorrarUsuarioEnBase { cuenta: login("ana") }).contains("no tiene usuario"));
        assert!(error(Cambio::CrearUsuarioEnBase { cuenta: rol_base("r"), usuario: "u".into() }).contains("no es un inicio de sesión"));
    }

    #[test]
    fn permisos_de_servidor() {
        let p = permiso("view server state", AmbitoPermiso::Servidor, EstadoPermiso::Concedido);
        assert_eq!(
            sql(Cambio::Conceder { cuenta: login("o'neil"), permiso: p.clone() }),
            ["EXEC master.sys.sp_executesql N'GRANT VIEW SERVER STATE TO [o''neil]'"]
        );
        let mut d = p.clone();
        d.estado = EstadoPermiso::Denegado;
        assert_eq!(sql(Cambio::Conceder { cuenta: rol_servidor("r"), permiso: d }), ["EXEC master.sys.sp_executesql N'DENY VIEW SERVER STATE TO [r]'"]);
        let mut w = p.clone();
        w.estado = EstadoPermiso::ConDelegacion;
        assert_eq!(sql(Cambio::Revocar { cuenta: login("a"), permiso: w }), ["EXEC master.sys.sp_executesql N'REVOKE VIEW SERVER STATE FROM [a] CASCADE'"]);
        assert!(error(Cambio::Conceder { cuenta: usuario_base("u"), permiso: p }).contains("permisos de servidor"));
    }

    #[test]
    fn permisos_de_base_esquema_y_objeto() {
        let c = login_con_usuario("ana", "ana_u");
        let base = permiso("CREATE TABLE", AmbitoPermiso::Base("tienda".into()), EstadoPermiso::Concedido);
        assert_eq!(sql(Cambio::Conceder { cuenta: c.clone(), permiso: base.clone() }), ["GRANT CREATE TABLE TO [ana_u]"]);
        assert_eq!(sql(Cambio::Revocar { cuenta: c.clone(), permiso: base.clone() }), ["REVOKE CREATE TABLE FROM [ana_u]"]);

        let esq = permiso("SELECT", AmbitoPermiso::Esquema { base: None, esquema: "ven]tas".into() }, EstadoPermiso::ConDelegacion);
        assert_eq!(sql(Cambio::Conceder { cuenta: c.clone(), permiso: esq.clone() }), ["GRANT SELECT ON SCHEMA::[ven]]tas] TO [ana_u] WITH GRANT OPTION"]);
        assert_eq!(sql(Cambio::QuitarDelegacion { cuenta: c.clone(), permiso: esq.clone() }), [
            "REVOKE GRANT OPTION FOR SELECT ON SCHEMA::[ven]]tas] FROM [ana_u] CASCADE"
        ]);
        assert_eq!(sql(Cambio::Revocar { cuenta: c.clone(), permiso: esq }), ["REVOKE SELECT ON SCHEMA::[ven]]tas] FROM [ana_u] CASCADE"]);

        let mut obj = permiso("UPDATE", tabla("dbo", "clientes"), EstadoPermiso::Denegado);
        obj.columnas = vec!["nombre".into(), "e]mail".into()];
        assert_eq!(sql(Cambio::Conceder { cuenta: c.clone(), permiso: obj.clone() }), ["DENY UPDATE ON OBJECT::[dbo].[clientes] ([nombre], [e]]mail]) TO [ana_u]"]);
        assert_eq!(sql(Cambio::Revocar { cuenta: c.clone(), permiso: obj }), ["REVOKE UPDATE ON OBJECT::[dbo].[clientes] ([nombre], [e]]mail]) FROM [ana_u]"]);
        let sin_esquema = AmbitoPermiso::Objeto { base: None, esquema: None, nombre: "p".into(), tipo: TipoObjetoPermiso::Procedimiento };
        assert_eq!(sql(Cambio::Conceder { cuenta: rol_base("r"), permiso: permiso("EXECUTE", sin_esquema, EstadoPermiso::Concedido) }), [
            "GRANT EXECUTE ON OBJECT::[p] TO [r]"
        ]);
        assert_eq!(sql(Cambio::Conceder { cuenta: usuario_base("app"), permiso: base.clone() }), ["GRANT CREATE TABLE TO [app]"]);
    }

    #[test]
    fn permisos_errores() {
        let base = permiso("SELECT", AmbitoPermiso::Base("b".into()), EstadoPermiso::Concedido);
        assert!(error(Cambio::Conceder { cuenta: login("ana"), permiso: base.clone() }).contains("primero cree su usuario en la base"));
        assert!(error(Cambio::Conceder { cuenta: rol_servidor("r"), permiso: base.clone() }).contains("solo puede tener permisos de servidor"));
        let todas = permiso("SELECT", AmbitoPermiso::TodasLasTablas { esquema: "dbo".into() }, EstadoPermiso::Concedido);
        assert!(matches!(sql_cambio(&Cambio::Conceder { cuenta: login_con_usuario("a", "a"), permiso: todas }), Err(Error::NoSoportado { .. })));
        let mut cols = base.clone();
        cols.columnas = vec!["c".into()];
        assert!(error(Cambio::Conceder { cuenta: login_con_usuario("a", "a"), permiso: cols }).contains("por columna"));
        let mut malo = base;
        malo.privilegio = "SELECT; DROP TABLE x".into();
        assert!(error(Cambio::Conceder { cuenta: login_con_usuario("a", "a"), permiso: malo }).contains("no es válido"));
    }

    #[test]
    fn consultas() {
        let v = consultas_cuentas(Some("tienda"));
        assert_eq!(v.len(), 5);
        assert!(!v[0].opcional && !v[2].opcional && v[4].opcional);
        assert!(v[4].sql.contains("LOGINPROPERTY"));
        // Inicio de sesión sin usuario: solo permisos de servidor.
        let p = consultas_permisos(&login("o'neil"), None);
        assert_eq!(p.len(), 1);
        assert!(p[0].sql.contains("sys.server_permissions") && p[0].sql.ends_with("p.name = 'o''neil'"));
        // Con usuario: los dos, el de base con el nombre del usuario.
        let p = consultas_permisos(&login_con_usuario("ana", "año"), Some("tienda"));
        assert_eq!(p.len(), 2);
        assert!(p[1].sql.contains("sys.database_permissions") && p[1].sql.ends_with("p.name = N'año'"));
        assert_eq!(consultas_permisos(&rol_base("r"), None).len(), 1);
        assert!(consultas_permisos(&rol_servidor("r"), None)[0].sql.contains("server_permissions"));
        assert!(consultas_permisos(&usuario_base("u"), None)[0].sql.contains("database_permissions"));
    }

    #[test]
    fn lectura_de_cuentas() {
        let servidor = conjunto(&["nombre", "tipo", "tipo_desc", "deshabilitado", "fijo", "usuario_en_base"], &[
            &[Some("sa"), Some("S"), Some("SQL_LOGIN"), Some("0"), Some("0"), Some("dbo")],
            &[Some("ana]x"), Some("S "), Some("SQL_LOGIN"), Some("1"), Some("0"), Some("ana]x")],
            &[Some("DOM\\o'neil"), Some("U"), Some("WINDOWS_LOGIN"), Some("false"), Some("0"), None],
            &[Some("DOM\\Ventas"), Some("G"), Some("WINDOWS_GROUP"), Some("0"), Some("0"), None],
            &[Some("NT SERVICE\\MSSQLSERVER"), Some("U"), Some("WINDOWS_LOGIN"), Some("0"), Some("0"), None],
            &[Some("##MS_PolicyEventProcessingLogin##"), Some("S"), Some("SQL_LOGIN"), Some("1"), Some("0"), None],
            &[Some("sysadmin"), Some("R"), Some("SERVER_ROLE"), None, Some("1"), None],
            &[Some("public"), Some("R"), Some("SERVER_ROLE"), None, Some("1"), None],
            &[Some("auditores"), Some("R"), Some("SERVER_ROLE"), None, Some("0"), None],
            &[Some("cert"), Some("C"), Some("CERTIFICATE_MAPPED_LOGIN"), Some("0"), Some("0"), None],
        ]);
        let miembros_servidor = conjunto(&["rol", "miembro"], &[
            &[Some("sysadmin"), Some("sa")],
            &[Some("sysadmin"), Some("auditores")],
            &[Some("auditores"), Some("ana]x")],
            &[Some("auditores"), Some("desconocido")],
        ]);
        let base = conjunto(&["nombre", "tipo", "tipo_desc", "fijo"], &[
            &[Some("public"), Some("R"), Some("DATABASE_ROLE"), Some("1")],
            &[Some("db_owner"), Some("R"), Some("DATABASE_ROLE"), Some("1")],
            &[Some("lectores'"), Some("R"), Some("DATABASE_ROLE"), Some("0")],
            &[Some("guest"), Some("S"), Some("SQL_USER"), Some("0")],
            &[Some("sys"), Some("S"), Some("SQL_USER"), Some("0")],
            &[Some("app"), Some("S"), Some("SQL_USER"), Some("0")],
            &[Some("DOM\\Grupo"), Some("G"), Some("WINDOWS_GROUP"), Some("0")],
        ]);
        let miembros_base = conjunto(&["rol", "miembro"], &[
            &[Some("db_owner"), Some("dbo")],
            &[Some("lectores'"), Some("ana]x")],
            &[Some("db_datareader"), Some("ana]x")],
            &[Some("db_datareader"), Some("lectores'")],
            &[Some("lectores'"), Some("app")],
        ]);
        let claves = conjunto(&["nombre", "politica", "caducidad", "debe_cambiar"], &[
            &[Some("sa"), Some("1"), Some("0"), Some("0")],
            &[Some("ana]x"), Some("1"), Some("1"), Some("1")],
        ]);
        let cuentas = cuentas_desde(&[servidor, miembros_servidor, base, miembros_base, claves]);
        let busca = |n: &str, aut: &str| {
            cuentas.iter().find(|c| c.nombre == n && c.autenticacion.as_deref() == Some(aut)).unwrap_or_else(|| panic!("falta {n} ({aut})"))
        };
        assert!(!cuentas.iter().any(|c| c.nombre == "cert"));
        assert_eq!(cuentas.len(), 16);

        let sa = busca("sa", "SQL_LOGIN");
        assert_eq!(sa.tipo, TipoCuenta::Usuario);
        assert_eq!(sa.usuario_en_base.as_deref(), Some("dbo"));
        assert_eq!(sa.miembro_de, ["sysadmin"]);
        assert_eq!(sa.roles_base, ["db_owner"]);
        assert!(sa.tiene(Atributo::Entrar) && sa.tiene(Atributo::PoliticaClaves) && !sa.tiene(Atributo::CaducidadClaves));
        assert!(!sa.de_sistema);

        let ana = busca("ana]x", "SQL_LOGIN");
        assert!(!ana.tiene(Atributo::Entrar));
        assert!(ana.tiene(Atributo::CaducidadClaves) && ana.tiene(Atributo::ClaveCaducada));
        assert_eq!(ana.miembro_de, ["auditores"]);
        assert_eq!(ana.roles_base, ["db_datareader", "lectores'"]);

        let o = busca("DOM\\o'neil", "WINDOWS_LOGIN");
        assert!(o.tiene(Atributo::Entrar) && o.usuario_en_base.is_none() && o.roles_base.is_empty());
        assert_eq!(busca("DOM\\Ventas", "WINDOWS_GROUP").tipo, TipoCuenta::Grupo);
        assert!(busca("NT SERVICE\\MSSQLSERVER", "WINDOWS_LOGIN").de_sistema);
        assert!(busca("##MS_PolicyEventProcessingLogin##", "SQL_LOGIN").de_sistema);

        let sysadmin = busca("sysadmin", ROL_SERVIDOR);
        assert!(sysadmin.tipo == TipoCuenta::RolFijo && sysadmin.de_sistema && sysadmin.atributos.is_empty());
        let auditores = busca("auditores", ROL_SERVIDOR);
        assert_eq!(auditores.tipo, TipoCuenta::Rol);
        assert_eq!(auditores.miembro_de, ["sysadmin"]);
        assert_eq!(clase(auditores), Clase::RolServidor);
        assert_eq!(busca("public", ROL_SERVIDOR).tipo, TipoCuenta::RolFijo);

        let public = busca("public", ROL_BASE);
        assert!(public.tipo == TipoCuenta::RolFijo && clase(public) == Clase::RolBase && public.de_sistema);
        let lectores = busca("lectores'", ROL_BASE);
        assert!(lectores.tipo == TipoCuenta::Rol && !lectores.de_sistema);
        assert_eq!(lectores.roles_base, ["db_datareader"]);
        assert_eq!(clase(lectores), Clase::RolBase);

        let app = busca("app", USUARIO_BASE);
        assert_eq!(app.usuario_en_base.as_deref(), Some("app"));
        assert_eq!(app.roles_base, ["lectores'"]);
        assert!(!app.de_sistema && clase(app) == Clase::UsuarioBase);
        assert!(busca("guest", USUARIO_BASE).de_sistema && busca("sys", USUARIO_BASE).de_sistema);
        assert_eq!(busca("DOM\\Grupo", USUARIO_BASE).tipo, TipoCuenta::Grupo);

        // Sin las consultas opcionales.
        let solo = cuentas_desde(&[
            conjunto(&["nombre", "tipo", "deshabilitado", "fijo", "usuario_en_base"], &[&[Some("a"), Some("S"), Some("0"), Some("0"), None]]),
            None,
            conjunto(&["nombre", "tipo", "fijo"], &[]),
            None,
            None,
        ]);
        assert_eq!(solo.len(), 1);
        assert_eq!(solo[0].atributos, [Atributo::Entrar]);
        assert!(cuentas_desde(&[]).is_empty());
    }

    #[test]
    fn lectura_de_permisos() {
        let c = login_con_usuario("ana", "ana");
        let servidor = conjunto(&["privilegio", "estado"], &[
            &[Some("CONNECT SQL"), Some("G")],
            &[Some("VIEW SERVER STATE"), Some("W")],
            &[Some("SHUTDOWN"), Some("D")],
            &[Some("ALTER TRACE"), Some("R")],
        ]);
        let base = conjunto(&["base", "clase", "privilegio", "estado", "esquema", "objeto", "tipo_objeto", "columna"], &[
            &[Some("tienda"), Some("0"), Some("CONNECT"), Some("G"), None, None, None, None],
            &[Some("tienda"), Some("0"), Some("CREATE TABLE"), Some("D"), None, None, None, None],
            &[Some("tienda"), Some("3"), Some("SELECT"), Some("W"), Some("ven]tas"), None, None, None],
            &[Some("tienda"), Some("1"), Some("SELECT"), Some("G"), Some("dbo"), Some("o'clientes"), Some("U "), None],
            &[Some("tienda"), Some("1"), Some("UPDATE"), Some("G"), Some("dbo"), Some("o'clientes"), Some("U "), Some("nombre")],
            &[Some("tienda"), Some("1"), Some("UPDATE"), Some("G"), Some("dbo"), Some("o'clientes"), Some("U "), Some("email")],
            &[Some("tienda"), Some("1"), Some("UPDATE"), Some("D"), Some("dbo"), Some("o'clientes"), Some("U "), Some("saldo")],
            &[Some("tienda"), Some("1"), Some("SELECT"), Some("G"), Some("dbo"), Some("resumen"), Some("V "), None],
            &[Some("tienda"), Some("1"), Some("EXECUTE"), Some("G"), Some("dbo"), Some("alta"), Some("P "), None],
            &[Some("tienda"), Some("1"), Some("EXECUTE"), Some("G"), Some("dbo"), Some("total"), Some("FN"), None],
            &[Some("tienda"), Some("1"), Some("UPDATE"), Some("G"), Some("dbo"), Some("contador"), Some("SO"), None],
            &[Some("tienda"), Some("1"), Some("SELECT"), Some("G"), Some("dbo"), None, None, None],
        ]);
        let v = permisos_desde(&c, None, &[servidor, base.clone()]);
        let p = |privilegio: &str, ambito: AmbitoPermiso, estado: EstadoPermiso, columnas: &[&str]| Permiso {
            privilegio: privilegio.into(),
            ambito,
            estado,
            columnas: columnas.iter().map(|c| c.to_string()).collect(),
        };
        let obj = |n: &str, tipo| AmbitoPermiso::Objeto { base: None, esquema: Some("dbo".into()), nombre: n.into(), tipo };
        assert_eq!(v, [
            p("CONNECT SQL", AmbitoPermiso::Servidor, EstadoPermiso::Concedido, &[]),
            p("VIEW SERVER STATE", AmbitoPermiso::Servidor, EstadoPermiso::ConDelegacion, &[]),
            p("SHUTDOWN", AmbitoPermiso::Servidor, EstadoPermiso::Denegado, &[]),
            p("CONNECT", AmbitoPermiso::Base("tienda".into()), EstadoPermiso::Concedido, &[]),
            p("CREATE TABLE", AmbitoPermiso::Base("tienda".into()), EstadoPermiso::Denegado, &[]),
            p("SELECT", AmbitoPermiso::Esquema { base: None, esquema: "ven]tas".into() }, EstadoPermiso::ConDelegacion, &[]),
            p("SELECT", obj("o'clientes", TipoObjetoPermiso::Tabla), EstadoPermiso::Concedido, &[]),
            p("UPDATE", obj("o'clientes", TipoObjetoPermiso::Tabla), EstadoPermiso::Concedido, &["nombre", "email"]),
            p("UPDATE", obj("o'clientes", TipoObjetoPermiso::Tabla), EstadoPermiso::Denegado, &["saldo"]),
            p("SELECT", obj("resumen", TipoObjetoPermiso::Vista), EstadoPermiso::Concedido, &[]),
            p("EXECUTE", obj("alta", TipoObjetoPermiso::Procedimiento), EstadoPermiso::Concedido, &[]),
            p("EXECUTE", obj("total", TipoObjetoPermiso::Rutina), EstadoPermiso::Concedido, &[]),
            p("UPDATE", obj("contador", TipoObjetoPermiso::Secuencia), EstadoPermiso::Concedido, &[]),
        ]);
        // La base de trabajo que se pasa manda sobre DB_NAME().
        let v = permisos_desde(&c, Some("Tienda2"), &[base]);
        assert_eq!(v[0].ambito, AmbitoPermiso::Base("Tienda2".into()));
        // Sin datos (consultas que fallaron), ningún permiso.
        let v = super::super::permisos_desde(Dialecto::SqlServer, &c, None, &[None, None]);
        assert!(v.is_empty());
    }

    #[test]
    fn ida_y_vuelta() {
        // Editar lo leído da el SQL esperado a través de las funciones
        // públicas.
        let antes = DetalleCuenta {
            cuenta: Cuenta { atributos: vec![Atributo::Entrar], roles_base: vec!["lectores".into()], ..login_con_usuario("ana", "ana") },
            permisos: vec![permiso("SELECT", tabla("dbo", "t"), EstadoPermiso::ConDelegacion)],
        };
        let mut despues = antes.clone();
        despues.cuenta.nombre = "ana2".into();
        despues.cuenta.poner(Atributo::Entrar, false);
        despues.cuenta.miembro_de = vec!["auditores".into()];
        despues.cuenta.roles_base = vec![];
        despues.permisos = vec![
            permiso("SELECT", tabla("dbo", "t"), EstadoPermiso::Concedido),
            permiso("VIEW SERVER STATE", AmbitoPermiso::Servidor, EstadoPermiso::Concedido),
        ];
        let cambios = diferencias(&antes, &despues, Some("Nueva1"));
        let s = sql_cambios(Dialecto::SqlServer, &cambios).unwrap();
        assert_eq!(
            s,
            "ALTER LOGIN [ana] WITH NAME = [ana2];\n\
             ALTER USER [ana] WITH NAME = [ana2];\n\
             ALTER LOGIN [ana2] DISABLE;\n\
             ALTER LOGIN [ana2] WITH PASSWORD = 'Nueva1';\n\
             ALTER SERVER ROLE [auditores] ADD MEMBER [ana2];\n\
             ALTER ROLE [lectores] DROP MEMBER [ana2];\n\
             REVOKE GRANT OPTION FOR SELECT ON OBJECT::[dbo].[t] FROM [ana2] CASCADE;\n\
             EXEC master.sys.sp_executesql N'GRANT VIEW SERVER STATE TO [ana2]';\n"
        );
    }
}
