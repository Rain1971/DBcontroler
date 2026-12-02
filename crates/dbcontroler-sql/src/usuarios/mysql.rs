//! Usuarios y permisos de MySQL y MariaDB.
//!
//! Una cuenta es `'usuario'@'equipo'`. Los roles son distintos en cada
//! motor:
//!
//! * MySQL 8: un rol es una cuenta más (`'rol'@'%'`), bloqueada y sin
//!   contraseña; se reconoce por eso o porque aparece como origen en
//!   `mysql.role_edges`. MySQL 5.7 no tiene roles.
//! * MariaDB: los roles no llevan equipo (`mysql.user.is_role = 'Y'`, con
//!   `Host` vacío), no se pueden renombrar y la pertenencia está en
//!   `mysql.roles_mapping`. MariaDB 11 tiene además `PUBLIC`, el rol que
//!   tienen todas las cuentas.
//!
//! Los permisos se leen de `information_schema` (servidor, base, tabla y
//! columna), donde la cuenta aparece como `'usuario'@'equipo'` sin escapar
//! las comillas, y de `mysql.procs_priv` los de rutinas.
//!
//! Los nombres de base de los `GRANT` se escriben tal cual: `_` y `%` son
//! comodines en ese nivel. Lo leído se guarda como lo da el servidor (con
//! o sin escapar), para poder revocarlo; las bases que se eligen de la lista
//! llegan escapadas (`usuarios::base_para_permiso`), para que el permiso no
//! valga para otras bases de nombre parecido. MariaDB no da en
//! `USER_PRIVILEGES` los permisos globales de un rol: se leen de
//! `SHOW GRANTS`, solo las líneas del propio rol.

use super::*;

const ATRIBUTOS: &[InfoAtributo] = &[
    InfoAtributo {
        atributo: Atributo::Bloqueada,
        etiqueta: "Cuenta bloqueada",
        explicacion: "No puede iniciar sesión hasta que se desbloquee. Conserva su contraseña y sus permisos.",
        solo_usuarios: true,
    },
    InfoAtributo {
        atributo: Atributo::ClaveCaducada,
        etiqueta: "Contraseña caducada",
        explicacion: "Al entrar tendrá que cambiar la contraseña antes de poder hacer nada más. \
                      Deja de estar caducada cuando se le pone una contraseña nueva.",
        solo_usuarios: true,
    },
];

/// Privilegios de una base (`base.*`), comunes a los dos motores.
const DE_BASE: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "CREATE",
    "DROP",
    "ALTER",
    "INDEX",
    "REFERENCES",
    "CREATE VIEW",
    "SHOW VIEW",
    "TRIGGER",
    "EXECUTE",
    "CREATE ROUTINE",
    "ALTER ROUTINE",
    "EVENT",
    "LOCK TABLES",
    "CREATE TEMPORARY TABLES",
];

/// Privilegios de todo el servidor (`*.*`) en MySQL: los de base y los
/// globales. `CREATE ROLE` y `DROP ROLE` son de MySQL 8.
const SERVIDOR_MYSQL: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "CREATE",
    "DROP",
    "ALTER",
    "INDEX",
    "REFERENCES",
    "CREATE VIEW",
    "SHOW VIEW",
    "TRIGGER",
    "EXECUTE",
    "CREATE ROUTINE",
    "ALTER ROUTINE",
    "EVENT",
    "LOCK TABLES",
    "CREATE TEMPORARY TABLES",
    "CREATE USER",
    "CREATE ROLE",
    "DROP ROLE",
    "CREATE TABLESPACE",
    "PROCESS",
    "RELOAD",
    "SHUTDOWN",
    "FILE",
    "SHOW DATABASES",
    "SUPER",
    "REPLICATION CLIENT",
    "REPLICATION SLAVE",
];

/// ¿Es un privilegio estático del servidor de MySQL (los que comparten la
/// delegación de `*.*`)? Los demás (`BACKUP_ADMIN`, `SYSTEM_USER`…) son
/// dinámicos y cada uno tiene su propia delegación.
pub(super) fn es_estatico_de_servidor(privilegio: &str) -> bool {
    let p = privilegio.trim();
    SERVIDOR_MYSQL.iter().any(|s| s.eq_ignore_ascii_case(p)) || ["USAGE", "GRANT OPTION", "ALL", "ALL PRIVILEGES"].iter().any(|s| s.eq_ignore_ascii_case(p))
}

fn dinamico_de_servidor(d: Dialecto, p: &Permiso) -> bool {
    d == Dialecto::MySql && p.ambito == AmbitoPermiso::Servidor && !es_estatico_de_servidor(&p.privilegio)
}

/// Privilegios de todo el servidor en MariaDB. `REPLICATION CLIENT` es el
/// nombre antiguo de `BINLOG MONITOR` (10.5): vale en todas las versiones y
/// la lectura lo traduce.
const SERVIDOR_MARIADB: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "CREATE",
    "DROP",
    "ALTER",
    "INDEX",
    "REFERENCES",
    "CREATE VIEW",
    "SHOW VIEW",
    "TRIGGER",
    "EXECUTE",
    "CREATE ROUTINE",
    "ALTER ROUTINE",
    "EVENT",
    "LOCK TABLES",
    "CREATE TEMPORARY TABLES",
    "CREATE USER",
    "CREATE TABLESPACE",
    "PROCESS",
    "RELOAD",
    "SHUTDOWN",
    "FILE",
    "SHOW DATABASES",
    "SUPER",
    "REPLICATION CLIENT",
    "REPLICATION SLAVE",
];

/// Privilegios de una tabla o vista.
const DE_TABLA: &[&str] = &[
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "CREATE",
    "DROP",
    "ALTER",
    "INDEX",
    "REFERENCES",
    "TRIGGER",
    "SHOW VIEW",
    "CREATE VIEW",
];

/// Privilegios de un procedimiento o función.
const DE_RUTINA: &[&str] = &["EXECUTE", "ALTER ROUTINE"];

/// Cuentas internas: se ven, pero la interfaz las oculta por defecto.
/// `root` no está: es la cuenta de administración de siempre.
const DE_SISTEMA: &[&str] = &["mysql.sys", "mysql.session", "mysql.infoschema", "mariadb.sys"];

pub(super) fn atributos(_d: Dialecto) -> &'static [InfoAtributo] {
    ATRIBUTOS
}

pub(super) fn privilegios(d: Dialecto, ambito: &AmbitoPermiso) -> &'static [&'static str] {
    match ambito {
        AmbitoPermiso::Servidor if d == Dialecto::MariaDb => SERVIDOR_MARIADB,
        AmbitoPermiso::Servidor => SERVIDOR_MYSQL,
        AmbitoPermiso::Base(_) => DE_BASE,
        AmbitoPermiso::Objeto { tipo: TipoObjetoPermiso::Rutina | TipoObjetoPermiso::Procedimiento, .. } => DE_RUTINA,
        AmbitoPermiso::Objeto { .. } => DE_TABLA,
        // La base es el esquema: no hay un nivel aparte.
        AmbitoPermiso::Esquema { .. } | AmbitoPermiso::TodasLasTablas { .. } => &[],
    }
}

// ---------------------------------------------------------------------
// Lectura de cuentas
// ---------------------------------------------------------------------

/// Orden de las consultas de cuentas: 0 cuentas, 1 pertenencia a roles y,
/// solo en MariaDB, 2 bloqueo.
pub(super) fn consultas_cuentas(d: Dialecto) -> Vec<ConsultaLectura> {
    match d {
        Dialecto::MariaDb => vec![
            ConsultaLectura {
                sql: "SELECT User AS nombre, Host AS host, plugin AS autenticacion, password_expired AS caducada, \
                      is_role AS es_rol, max_user_connections AS limite FROM mysql.user"
                    .into(),
                opcional: false,
            },
            // Existe desde 10.0.5, pero leerla pide permiso sobre `mysql`.
            ConsultaLectura { sql: "SELECT User AS nombre, Host AS host, Role AS rol FROM mysql.roles_mapping".into(), opcional: true },
            // El bloqueo (10.4.2 y posteriores) solo está en `global_priv`:
            // la vista `mysql.user` no lo muestra.
            ConsultaLectura {
                sql: "SELECT User AS nombre, Host AS host, JSON_VALUE(Priv, '$.account_locked') AS bloqueada FROM mysql.global_priv".into(),
                opcional: true,
            },
        ],
        _ => vec![
            ConsultaLectura {
                sql: "SELECT User AS nombre, Host AS host, plugin AS autenticacion, account_locked AS bloqueada, \
                      password_expired AS caducada, max_user_connections AS limite, \
                      CASE WHEN authentication_string = '' THEN 'Y' ELSE 'N' END AS sin_clave FROM mysql.user"
                    .into(),
                opcional: false,
            },
            // MySQL 8; en 5.7 no existe y se sigue sin roles.
            ConsultaLectura {
                sql: "SELECT FROM_USER AS rol, FROM_HOST AS rol_host, TO_USER AS nombre, TO_HOST AS host FROM mysql.role_edges".into(),
                opcional: true,
            },
        ],
    }
}

/// Texto de un rol para [`Cuenta::miembro_de`]: solo el nombre si su host
/// es `%` (o, en MariaDB, siempre) y `nombre@host` si no. Un nombre con `@`
/// lleva siempre el host para que [`rol_sql`] lo separe bien.
fn texto_rol(nombre: &str, host: Option<&str>) -> String {
    match host {
        Some(h) if h != "%" || nombre.contains('@') => format!("{nombre}@{h}"),
        _ => nombre.to_string(),
    }
}

/// ¿Es la fila de la cuenta (nombre exacto, host sin distinguir
/// mayúsculas; el host vacío de los roles de MariaDB es `None`)?
fn es_de(c: &Cuenta, nombre: &str, host: &str) -> bool {
    c.nombre == nombre && c.host.as_deref().unwrap_or("").eq_ignore_ascii_case(host)
}

pub(super) fn cuentas_desde(d: Dialecto, conjuntos: &[Option<Conjunto>]) -> Vec<Cuenta> {
    let Some(Some(usuarios)) = conjuntos.first() else {
        return Vec::new();
    };
    let mariadb = d == Dialecto::MariaDb;
    let mut cuentas = Vec::new();
    for f in &usuarios.filas {
        let Some(nombre) = usuarios.valor(f, "nombre") else {
            continue;
        };
        let host = usuarios.valor(f, "host").unwrap_or("");
        let es_rol = if mariadb {
            usuarios.si(f, "es_rol")
        } else {
            // Un rol de MySQL 8 se crea bloqueado, con la contraseña caducada
            // y sin contraseña.
            usuarios.si(f, "bloqueada") && usuarios.si(f, "caducada") && usuarios.si(f, "sin_clave")
        };
        let mut c = Cuenta {
            nombre: nombre.to_string(),
            // En MariaDB los roles no tienen equipo.
            host: if mariadb && es_rol { None } else { Some(host.to_string()) },
            tipo: if es_rol { TipoCuenta::Rol } else { TipoCuenta::Usuario },
            limite_conexiones: usuarios.valor(f, "limite").and_then(|v| v.trim().parse::<i64>().ok()).filter(|n| *n > 0),
            autenticacion: usuarios.valor(f, "autenticacion").filter(|v| !v.is_empty()).map(str::to_string),
            de_sistema: DE_SISTEMA.contains(&nombre) || (mariadb && es_rol && nombre == "PUBLIC"),
            ..Default::default()
        };
        if !es_rol {
            c.poner(Atributo::Bloqueada, usuarios.si(f, "bloqueada"));
            c.poner(Atributo::ClaveCaducada, usuarios.si(f, "caducada"));
        }
        cuentas.push(c);
    }
    if mariadb {
        if let Some(Some(bloqueo)) = conjuntos.get(2) {
            for f in &bloqueo.filas {
                let (Some(n), h) = (bloqueo.valor(f, "nombre"), bloqueo.valor(f, "host").unwrap_or("")) else {
                    continue;
                };
                if let Some(c) = cuentas.iter_mut().find(|c| c.tipo == TipoCuenta::Usuario && es_de(c, n, h)) {
                    c.poner(Atributo::Bloqueada, bloqueo.si(f, "bloqueada"));
                }
            }
        }
        if let Some(Some(roles)) = conjuntos.get(1) {
            for f in &roles.filas {
                let (Some(n), Some(r)) = (roles.valor(f, "nombre"), roles.valor(f, "rol")) else {
                    continue;
                };
                let h = roles.valor(f, "host").unwrap_or("");
                if let Some(c) = cuentas.iter_mut().find(|c| es_de(c, n, h)) {
                    c.miembro_de.push(r.to_string());
                }
            }
        }
    } else if let Some(Some(aristas)) = conjuntos.get(1) {
        for f in &aristas.filas {
            let (Some(n), Some(r)) = (aristas.valor(f, "nombre"), aristas.valor(f, "rol")) else {
                continue;
            };
            let (h, rh) = (aristas.valor(f, "host").unwrap_or("%"), aristas.valor(f, "rol_host").unwrap_or("%"));
            // Lo que se da como rol es un rol aunque tenga contraseña.
            if let Some(c) = cuentas.iter_mut().find(|c| es_de(c, r, rh)) {
                c.tipo = TipoCuenta::Rol;
                c.atributos.clear();
            }
            if let Some(c) = cuentas.iter_mut().find(|c| es_de(c, n, h)) {
                c.miembro_de.push(texto_rol(r, Some(rh)));
            }
        }
    }
    for c in &mut cuentas {
        c.miembro_de.sort_by_key(|r| r.to_lowercase());
        c.miembro_de.dedup();
    }
    cuentas
}

// ---------------------------------------------------------------------
// Lectura de permisos
// ---------------------------------------------------------------------

/// La cuenta como la escribe `information_schema` en `GRANTEE`:
/// `'nombre'@'host'`, sin escapar las comillas de dentro (`'PUBLIC'@''`
/// para un rol de MariaDB).
fn grantee(c: &Cuenta) -> String {
    format!("'{}'@'{}'", c.nombre, host_de(c))
}

/// Host con el que la cuenta está guardada en `mysql.*`: vacío para los
/// roles de MariaDB, `%` si no se ha dicho.
fn host_de(c: &Cuenta) -> &str {
    c.host.as_deref().unwrap_or(if c.tipo == TipoCuenta::Usuario { "%" } else { "" })
}

/// Orden de las consultas de permisos: 0 servidor, 1 bases, 2 tablas,
/// 3 columnas, 4 rutinas.
pub(super) fn consultas_permisos(d: Dialecto, cuenta: &Cuenta) -> Vec<ConsultaLectura> {
    let g = d.literal_texto(&grantee(cuenta));
    let tipo_tabla = "LEFT JOIN information_schema.TABLES t ON t.TABLE_SCHEMA = p.TABLE_SCHEMA AND t.TABLE_NAME = p.TABLE_NAME";
    vec![
        ConsultaLectura {
            sql: format!("SELECT PRIVILEGE_TYPE AS privilegio, IS_GRANTABLE AS delegable FROM information_schema.USER_PRIVILEGES WHERE GRANTEE = {g}"),
            opcional: false,
        },
        ConsultaLectura {
            sql: format!(
                "SELECT TABLE_SCHEMA AS base, PRIVILEGE_TYPE AS privilegio, IS_GRANTABLE AS delegable \
                 FROM information_schema.SCHEMA_PRIVILEGES WHERE GRANTEE = {g}"
            ),
            opcional: false,
        },
        ConsultaLectura {
            sql: format!(
                "SELECT p.TABLE_SCHEMA AS base, p.TABLE_NAME AS objeto, p.PRIVILEGE_TYPE AS privilegio, p.IS_GRANTABLE AS delegable, \
                 t.TABLE_TYPE AS tipo FROM information_schema.TABLE_PRIVILEGES p {tipo_tabla} WHERE p.GRANTEE = {g}"
            ),
            opcional: false,
        },
        ConsultaLectura {
            sql: format!(
                "SELECT p.TABLE_SCHEMA AS base, p.TABLE_NAME AS objeto, p.COLUMN_NAME AS columna, p.PRIVILEGE_TYPE AS privilegio, \
                 p.IS_GRANTABLE AS delegable, t.TABLE_TYPE AS tipo FROM information_schema.COLUMN_PRIVILEGES p {tipo_tabla} \
                 WHERE p.GRANTEE = {g} ORDER BY p.TABLE_SCHEMA, p.TABLE_NAME, p.PRIVILEGE_TYPE, p.COLUMN_NAME"
            ),
            opcional: false,
        },
        // Pide permiso de lectura sobre `mysql`.
        ConsultaLectura {
            sql: format!(
                "SELECT Db AS base, Routine_name AS objeto, Routine_type AS tipo, Proc_priv AS privilegios \
                 FROM mysql.procs_priv WHERE User = {} AND Host = {}",
                d.literal_texto(&cuenta.nombre),
                d.literal_texto(host_de(cuenta))
            ),
            opcional: true,
        },
        // MariaDB no da en USER_PRIVILEGES los permisos globales de un rol:
        // se leen de SHOW GRANTS. Vacía para los demás.
        ConsultaLectura {
            sql: if rol_mariadb(d, cuenta) {
                format!("SHOW GRANTS FOR {}", d.citar(&cuenta.nombre))
            } else {
                "SELECT NULL AS g FROM DUAL WHERE 1 = 0".into()
            },
            opcional: true,
        },
    ]
}

/// Nombre del privilegio como se escribe en el SQL. `USAGE` (ningún
/// privilegio) da `None`; en MariaDB, `BINLOG MONITOR` vuelve a su nombre
/// antiguo, que es el que se ofrece.
fn privilegio_leido(d: Dialecto, p: &str) -> Option<String> {
    let p = p.trim().to_uppercase();
    match p.as_str() {
        "" | "USAGE" => None,
        "BINLOG MONITOR" if d == Dialecto::MariaDb => Some("REPLICATION CLIENT".into()),
        _ => Some(p),
    }
}

fn estado(delegable: bool) -> EstadoPermiso {
    if delegable { EstadoPermiso::ConDelegacion } else { EstadoPermiso::Concedido }
}

fn tipo_tabla(tipo: Option<&str>) -> TipoObjetoPermiso {
    match tipo.map(str::to_ascii_uppercase).as_deref() {
        Some("VIEW" | "SYSTEM VIEW") => TipoObjetoPermiso::Vista,
        Some("SEQUENCE") => TipoObjetoPermiso::Secuencia,
        _ => TipoObjetoPermiso::Tabla,
    }
}

fn objeto(base: &str, nombre: &str, tipo: TipoObjetoPermiso) -> AmbitoPermiso {
    AmbitoPermiso::Objeto { base: Some(base.to_string()), esquema: None, nombre: nombre.to_string(), tipo }
}

pub(super) fn permisos_desde(d: Dialecto, _cuenta: &Cuenta, conjuntos: &[Option<Conjunto>]) -> Vec<Permiso> {
    let mut v = Vec::new();
    let conjunto = |i: usize| conjuntos.get(i).and_then(Option::as_ref);
    let mut anadir = |privilegio: Option<String>, ambito: AmbitoPermiso, delegable: bool, columnas: Vec<String>| {
        if let Some(privilegio) = privilegio {
            v.push(Permiso { privilegio, ambito, estado: estado(delegable), columnas });
        }
    };
    if let Some(c) = conjunto(0) {
        for f in &c.filas {
            anadir(privilegio_leido(d, c.valor(f, "privilegio").unwrap_or("")), AmbitoPermiso::Servidor, c.si(f, "delegable"), vec![]);
        }
    }
    if let Some(c) = conjunto(1) {
        for f in &c.filas {
            let Some(b) = c.valor(f, "base") else { continue };
            anadir(privilegio_leido(d, c.valor(f, "privilegio").unwrap_or("")), AmbitoPermiso::Base(b.to_string()), c.si(f, "delegable"), vec![]);
        }
    }
    if let Some(c) = conjunto(2) {
        for f in &c.filas {
            let (Some(b), Some(o)) = (c.valor(f, "base"), c.valor(f, "objeto")) else { continue };
            let ambito = objeto(b, o, tipo_tabla(c.valor(f, "tipo")));
            anadir(privilegio_leido(d, c.valor(f, "privilegio").unwrap_or("")), ambito, c.si(f, "delegable"), vec![]);
        }
    }
    // Una fila por columna: se juntan las del mismo privilegio sobre la
    // misma tabla.
    if let Some(c) = conjunto(3) {
        let mut grupos: Vec<(String, AmbitoPermiso, bool, Vec<String>)> = Vec::new();
        for f in &c.filas {
            let (Some(b), Some(o), Some(col)) = (c.valor(f, "base"), c.valor(f, "objeto"), c.valor(f, "columna")) else { continue };
            let Some(p) = privilegio_leido(d, c.valor(f, "privilegio").unwrap_or("")) else { continue };
            let ambito = objeto(b, o, tipo_tabla(c.valor(f, "tipo")));
            let delegable = c.si(f, "delegable");
            match grupos.iter_mut().find(|g| g.0 == p && g.1 == ambito && g.2 == delegable) {
                Some(g) => g.3.push(col.to_string()),
                None => grupos.push((p, ambito, delegable, vec![col.to_string()])),
            }
        }
        for (p, ambito, delegable, columnas) in grupos {
            anadir(Some(p), ambito, delegable, columnas);
        }
    }
    if let Some(c) = conjunto(5) {
        let destino = d.citar(&_cuenta.nombre);
        for f in &c.filas {
            let Some((privs, delegable)) = f.first().and_then(|x| x.as_deref()).and_then(|l| globales_de_show_grants(l, &destino)) else { continue };
            for p in privs {
                // ALL PRIVILEGES: uno a uno, como da USER_PRIVILEGES a los
                // usuarios, para poder quitar uno suelto.
                if p == "ALL PRIVILEGES" || p == "ALL" {
                    for q in privilegios(d, &AmbitoPermiso::Servidor) {
                        anadir(Some(q.to_string()), AmbitoPermiso::Servidor, delegable, vec![]);
                    }
                    continue;
                }
                anadir(privilegio_leido(d, &p), AmbitoPermiso::Servidor, delegable, vec![]);
            }
        }
    }
    // `Proc_priv` es un conjunto: `Execute,Alter Routine,Grant`.
    if let Some(c) = conjunto(4) {
        for f in &c.filas {
            let (Some(b), Some(o)) = (c.valor(f, "base"), c.valor(f, "objeto")) else { continue };
            let tipo = match c.valor(f, "tipo").map(str::to_ascii_uppercase).as_deref() {
                Some("PROCEDURE") => TipoObjetoPermiso::Procedimiento,
                Some("FUNCTION") => TipoObjetoPermiso::Rutina,
                // Paquetes de MariaDB en modo Oracle: no se gestionan.
                _ => continue,
            };
            let privs: Vec<String> = c.valor(f, "privilegios").unwrap_or("").split(',').map(|p| p.trim().to_uppercase()).collect();
            let delegable = privs.iter().any(|p| p == "GRANT");
            for p in privs.into_iter().filter(|p| p != "GRANT") {
                anadir(privilegio_leido(d, &p), objeto(b, o, tipo), delegable, vec![]);
            }
        }
    }
    v
}

// ---------------------------------------------------------------------
// SQL de los cambios
// ---------------------------------------------------------------------

fn no_soportado(d: Dialecto, operacion: &str) -> Error {
    Error::NoSoportado { operacion: operacion.into(), dialecto: d }
}

/// ¿Es un rol de MariaDB (sin equipo)?
fn rol_mariadb(d: Dialecto, c: &Cuenta) -> bool {
    d == Dialecto::MariaDb && c.tipo != TipoCuenta::Usuario
}

/// La cuenta en el SQL: `` `nombre`@`host` `` (con `%` si no lleva host) o,
/// para un rol de MariaDB, solo `` `nombre` ``. Se citan con acentos graves
/// para que la barra invertida no dependa de `NO_BACKSLASH_ESCAPES`.
fn cuenta_sql(d: Dialecto, c: &Cuenta) -> String {
    if rol_mariadb(d, c) {
        d.citar(&c.nombre)
    } else {
        format!("{}@{}", d.citar(&c.nombre), d.citar(c.host.as_deref().unwrap_or("%")))
    }
}

/// Un rol de [`Cuenta::miembro_de`] en el SQL. En MySQL, `nombre@host` se
/// separa por la última `@` y sin host vale `%`; en MariaDB los roles no
/// tienen host y el texto es el nombre entero.
fn rol_sql(d: Dialecto, rol: &str) -> Result<String> {
    if rol.trim().is_empty() {
        return Err(Error::Invalido("Falta el nombre del rol".into()));
    }
    if d == Dialecto::MariaDb {
        return Ok(d.citar(rol));
    }
    Ok(match rol.rsplit_once('@') {
        Some((n, h)) if !n.is_empty() => format!("{}@{}", d.citar(n), d.citar(h)),
        _ => format!("{}@{}", d.citar(rol), d.citar("%")),
    })
}

/// Escapa `\`, `_` y `%` de un nombre de base para un `GRANT` a nivel de
/// base.
pub(super) fn escapar_comodines(b: &str) -> String {
    let mut r = String::with_capacity(b.len() + 4);
    for c in b.chars() {
        if matches!(c, '\\' | '_' | '%') {
            r.push('\\');
        }
        r.push(c);
    }
    r
}

/// Nombre de base sin el escape de los comodines (para enseñarlo). Un
/// patrón escrito a mano (`ventas_%` sin escapar) se queda como está.
pub(super) fn quitar_escape(b: &str) -> String {
    let mut r = String::with_capacity(b.len());
    let mut it = b.chars();
    while let Some(c) = it.next() {
        if c == '\\'
            && let Some(n) = it.clone().next()
            && matches!(n, '\\' | '_' | '%')
        {
            r.push(n);
            it.next();
            continue;
        }
        r.push(c);
    }
    r
}

/// Privilegios globales de una línea de `SHOW GRANTS`
/// (`GRANT RELOAD, PROCESS ON *.* TO `rol` [WITH GRANT OPTION]`).
fn globales_de_show_grants(linea: &str, destino: &str) -> Option<(Vec<String>, bool)> {
    let l = linea.trim();
    let resto = l.strip_prefix("GRANT ")?;
    let i = resto.find(" ON *.* TO ")?;
    // SHOW GRANTS de un rol trae también las líneas de los roles que tiene
    // concedidos: solo valen las suyas.
    let tras = &resto[i + " ON *.* TO ".len()..];
    if !(tras == destino || tras.starts_with(&format!("{destino} "))) {
        return None;
    }
    let privs: Vec<String> = resto[..i].split(',').map(|p| p.trim().to_uppercase()).filter(|p| !p.is_empty()).collect();
    // Las líneas de pertenencia a roles (`GRANT rol TO …`) no llevan ON.
    Some((privs, l.ends_with("WITH GRANT OPTION")))
}

/// Nivel de un `GRANT`: `*.*`, `` `base`.* ``, `` `base`.`tabla` ``,
/// `` PROCEDURE `base`.`p` `` o `` FUNCTION `base`.`f` ``.
fn nivel(d: Dialecto, ambito: &AmbitoPermiso) -> Result<String> {
    match ambito {
        AmbitoPermiso::Servidor => Ok("*.*".into()),
        AmbitoPermiso::Base(b) if b.is_empty() => Err(Error::Invalido("Falta el nombre de la base de datos".into())),
        // El nombre va tal cual: es el patrón del servidor (`_` y `%` son
        // comodines). Las bases elegidas de la lista llegan ya escapadas
        // (`usuarios::base_para_permiso`) y lo leído se devuelve como
        // estaba, para poder revocarlo.
        AmbitoPermiso::Base(b) => Ok(format!("{}.*", d.citar(b))),
        AmbitoPermiso::Objeto { base, nombre, tipo, .. } => {
            let Some(b) = base.as_deref().filter(|b| !b.is_empty()) else {
                return Err(Error::Invalido(format!("Falta la base de datos de {nombre}")));
            };
            if nombre.is_empty() {
                return Err(Error::Invalido("Falta el nombre del objeto".into()));
            }
            let o = format!("{}.{}", d.citar(b), d.citar(nombre));
            Ok(match tipo {
                TipoObjetoPermiso::Procedimiento => format!("PROCEDURE {o}"),
                TipoObjetoPermiso::Rutina => format!("FUNCTION {o}"),
                TipoObjetoPermiso::Tabla | TipoObjetoPermiso::Vista | TipoObjetoPermiso::Secuencia => o,
            })
        }
        AmbitoPermiso::Esquema { .. } | AmbitoPermiso::TodasLasTablas { .. } => {
            Err(no_soportado(d, "dar permisos por esquema (en este motor la base es el esquema)"))
        }
    }
}

/// Privilegio con sus columnas: `SELECT`, `` UPDATE (`a`, `b`) ``. El
/// nombre solo puede tener letras, números, espacios y `_`, que es lo que
/// tienen todos los privilegios, también los dinámicos de MySQL 8.
fn privilegio_sql(d: Dialecto, p: &Permiso) -> Result<String> {
    let nombre = p.privilegio.trim().to_uppercase();
    if nombre.is_empty() || !nombre.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '_') {
        return Err(Error::Invalido(format!("Privilegio no válido: {}", p.privilegio)));
    }
    if p.columnas.is_empty() {
        return Ok(nombre);
    }
    match &p.ambito {
        AmbitoPermiso::Objeto { tipo: TipoObjetoPermiso::Tabla | TipoObjetoPermiso::Vista, .. } => {}
        _ => return Err(Error::Invalido("Los permisos por columna solo se dan sobre una tabla o vista".into())),
    }
    let columnas: Vec<String> = p.columnas.iter().map(|c| d.citar(c)).collect();
    Ok(format!("{nombre} ({})", columnas.join(", ")))
}

fn sin_denegar(d: Dialecto, p: &Permiso) -> Result<()> {
    if p.estado == EstadoPermiso::Denegado {
        Err(no_soportado(d, "denegar permisos"))
    } else {
        Ok(())
    }
}

fn solo_usuarios(d: Dialecto, c: &Cuenta, que: &str) -> Result<()> {
    match c.tipo {
        TipoCuenta::Usuario => Ok(()),
        _ if d == Dialecto::MySql && c.tipo == TipoCuenta::Rol => Ok(()),
        _ => Err(Error::Invalido(format!("{que}: los roles no lo tienen"))),
    }
}

pub(super) fn sql_cambio(d: Dialecto, c: &Cambio) -> Result<Vec<String>> {
    let s = match c {
        Cambio::Crear { cuenta, clave } => {
            validar_nombre(d, &cuenta.nombre)?;
            match cuenta.tipo {
                TipoCuenta::Usuario => {
                    let mut s = format!("CREATE USER {}", cuenta_sql(d, cuenta));
                    if let Some(clave) = clave {
                        s.push_str(&format!(" IDENTIFIED BY {}", d.literal_texto(clave)));
                    }
                    match cuenta.limite_conexiones {
                        Some(n) if n < 0 => return Err(Error::Invalido("El límite de conexiones no puede ser negativo".into())),
                        Some(n) if n > 0 => s.push_str(&format!(" WITH MAX_USER_CONNECTIONS {n}")),
                        _ => {}
                    }
                    // MariaDB pide este orden; MySQL admite los dos.
                    if cuenta.tiene(Atributo::Bloqueada) {
                        s.push_str(" ACCOUNT LOCK");
                    }
                    if cuenta.tiene(Atributo::ClaveCaducada) {
                        s.push_str(" PASSWORD EXPIRE");
                    }
                    if let Some(a) = cuenta.atributos.iter().find(|a| !matches!(a, Atributo::Bloqueada | Atributo::ClaveCaducada)) {
                        return Err(no_soportado(d, &format!("el atributo {a:?}")));
                    }
                    s
                }
                // Un rol no inicia sesión: en MySQL 8 se crea ya bloqueado,
                // así que sus atributos no se escriben. El límite de
                // conexiones (solo MySQL) no cabe en `CREATE ROLE`: va aparte.
                TipoCuenta::Rol => {
                    if clave.is_some() {
                        return Err(Error::Invalido("Un rol no tiene contraseña".into()));
                    }
                    let crear = format!("CREATE ROLE {}", cuenta_sql(d, cuenta));
                    match cuenta.limite_conexiones {
                        Some(n) if n < 0 => return Err(Error::Invalido("El límite de conexiones no puede ser negativo".into())),
                        Some(n) if n > 0 && d == Dialecto::MySql => {
                            return Ok(vec![crear, format!("ALTER USER {} WITH MAX_USER_CONNECTIONS {n}", cuenta_sql(d, cuenta))]);
                        }
                        _ => crear,
                    }
                }
                TipoCuenta::RolFijo | TipoCuenta::Grupo => return Err(no_soportado(d, "crear este tipo de cuenta")),
            }
        }
        Cambio::Borrar(cuenta) => match cuenta.tipo {
            TipoCuenta::Usuario => format!("DROP USER {}", cuenta_sql(d, cuenta)),
            TipoCuenta::Rol if !cuenta.de_sistema => format!("DROP ROLE {}", cuenta_sql(d, cuenta)),
            _ => return Err(Error::Invalido(format!("{} es una cuenta del sistema y no se puede borrar", id_cuenta(cuenta)))),
        },
        Cambio::Renombrar { cuenta, nuevo } => {
            validar_nombre(d, nuevo)?;
            if rol_mariadb(d, cuenta) {
                return Err(no_soportado(d, "renombrar un rol"));
            }
            let destino = Cuenta { nombre: nuevo.clone(), ..cuenta.clone() };
            format!("RENAME USER {} TO {}", cuenta_sql(d, cuenta), cuenta_sql(d, &destino))
        }
        Cambio::CambiarHost { cuenta, nuevo } => {
            if rol_mariadb(d, cuenta) {
                return Err(Error::Invalido("Los roles de MariaDB no tienen equipo".into()));
            }
            if nuevo.is_empty() {
                return Err(Error::Invalido("Falta el equipo (por ejemplo % para cualquiera)".into()));
            }
            let destino = Cuenta { host: Some(nuevo.clone()), ..cuenta.clone() };
            format!("RENAME USER {} TO {}", cuenta_sql(d, cuenta), cuenta_sql(d, &destino))
        }
        Cambio::CambiarClave { cuenta, clave } | Cambio::CambiarClaveSinPolitica { cuenta, clave } => {
            if cuenta.tipo != TipoCuenta::Usuario {
                return Err(Error::Invalido("Un rol no tiene contraseña".into()));
            }
            // Si la cuenta sigue con «Contraseña caducada», la nueva se da
            // caducada en la misma sentencia (cambiar la contraseña quita la
            // marca).
            let caducada = if cuenta.tiene(Atributo::ClaveCaducada) { " PASSWORD EXPIRE" } else { "" };
            // MySQL 8.4 trae `mysql_native_password` desactivado y
            // `IDENTIFIED BY` conserva el método de la cuenta: la contraseña
            // nueva se guarda con el de siempre de MySQL 8.
            let metodo = if d == Dialecto::MySql && cuenta.autenticacion.as_deref().is_some_and(|a| a.eq_ignore_ascii_case("mysql_native_password")) {
                " WITH caching_sha2_password"
            } else {
                ""
            };
            format!("ALTER USER {} IDENTIFIED{metodo} BY {}{caducada}", cuenta_sql(d, cuenta), d.literal_texto(clave))
        }
        Cambio::Atributo { cuenta, atributo, activo } => match atributo {
            Atributo::Bloqueada => {
                solo_usuarios(d, cuenta, "Bloquear la cuenta")?;
                format!("ALTER USER {} ACCOUNT {}", cuenta_sql(d, cuenta), if *activo { "LOCK" } else { "UNLOCK" })
            }
            Atributo::ClaveCaducada if *activo => {
                solo_usuarios(d, cuenta, "Caducar la contraseña")?;
                format!("ALTER USER {} PASSWORD EXPIRE", cuenta_sql(d, cuenta))
            }
            // `PASSWORD EXPIRE NEVER` cambia la política, no la marca de
            // caducada: en los dos motores solo la quita una contraseña nueva.
            Atributo::ClaveCaducada => {
                return Err(Error::Invalido(
                    "La contraseña deja de estar caducada al ponerle una nueva: escribe una contraseña nueva en lugar de desmarcar la casilla".into(),
                ));
            }
            _ => return Err(no_soportado(d, &format!("el atributo {atributo:?}"))),
        },
        Cambio::LimiteConexiones { cuenta, limite } => {
            solo_usuarios(d, cuenta, "Límite de conexiones")?;
            let n = limite.unwrap_or(0);
            if n < 0 {
                return Err(Error::Invalido("El límite de conexiones no puede ser negativo".into()));
            }
            // 0 = sin límite propio.
            format!("ALTER USER {} WITH MAX_USER_CONNECTIONS {n}", cuenta_sql(d, cuenta))
        }
        Cambio::Caducidad { .. } => return Err(no_soportado(d, "la fecha de caducidad de la contraseña")),
        // Si la cuenta ya puede delegar en ese nivel, el privilegio nuevo
        // también queda delegable aunque no lleve `WITH GRANT OPTION`.
        Cambio::Conceder { cuenta, permiso } => {
            sin_denegar(d, permiso)?;
            let delegar = if permiso.estado == EstadoPermiso::ConDelegacion { " WITH GRANT OPTION" } else { "" };
            format!("GRANT {} ON {} TO {}{delegar}", privilegio_sql(d, permiso)?, nivel(d, &permiso.ambito)?, cuenta_sql(d, cuenta))
        }
        // Quitar un privilegio no quita la delegación de su nivel, que es
        // común a todos los privilegios de ese nivel.
        Cambio::Revocar { cuenta, permiso } => {
            sin_denegar(d, permiso)?;
            format!("REVOKE {} ON {} FROM {}", privilegio_sql(d, permiso)?, nivel(d, &permiso.ambito)?, cuenta_sql(d, cuenta))
        }
        // En MySQL y MariaDB la delegación (`GRANT OPTION`) es de un nivel,
        // no de un privilegio: esto la quita para todos los privilegios de
        // la cuenta sobre ese mismo servidor, base, tabla o rutina.
        // Salvo los privilegios dinámicos de MySQL 8, que la llevan cada uno
        // por su cuenta: se quita y se vuelve a dar sin delegación.
        Cambio::QuitarDelegacion { cuenta, permiso } if dinamico_de_servidor(d, permiso) => {
            let (p, c) = (privilegio_sql(d, permiso)?, cuenta_sql(d, cuenta));
            return Ok(vec![format!("REVOKE {p} ON *.* FROM {c}"), format!("GRANT {p} ON *.* TO {c}")]);
        }
        Cambio::QuitarDelegacion { cuenta, permiso } => {
            format!("REVOKE GRANT OPTION ON {} FROM {}", nivel(d, &permiso.ambito)?, cuenta_sql(d, cuenta))
        }
        // En MySQL 8 un rol concedido no está activo al entrar salvo que
        // sea uno de sus roles por defecto o el servidor tenga
        // `activate_all_roles_on_login`: a un usuario se le dejan todos sus
        // roles por defecto, para que tenga sus permisos al conectar.
        Cambio::AnadirARol { cuenta, rol } => {
            let grant = format!("GRANT {} TO {}", rol_sql(d, rol)?, cuenta_sql(d, cuenta));
            if d == Dialecto::MySql && cuenta.tipo == TipoCuenta::Usuario {
                return Ok(vec![grant, format!("SET DEFAULT ROLE ALL TO {}", cuenta_sql(d, cuenta))]);
            }
            grant
        }
        Cambio::QuitarDeRol { cuenta, rol } => format!("REVOKE {} FROM {}", rol_sql(d, rol)?, cuenta_sql(d, cuenta)),
        Cambio::AnadirARolDeBase { .. } | Cambio::QuitarDeRolDeBase { .. } => return Err(no_soportado(d, "los roles de base")),
        Cambio::CrearUsuarioEnBase { .. } | Cambio::BorrarUsuarioEnBase { .. } => {
            return Err(no_soportado(d, "los usuarios de base (las cuentas son de todo el servidor)"));
        }
    };
    Ok(vec![s])
}

#[cfg(test)]
mod tests {
    use super::*;

    const AMBOS: [Dialecto; 2] = [Dialecto::MySql, Dialecto::MariaDb];

    fn usuario(n: &str, h: &str) -> Cuenta {
        Cuenta { nombre: n.into(), host: Some(h.into()), ..Default::default() }
    }

    fn rol(d: Dialecto, n: &str) -> Cuenta {
        Cuenta { nombre: n.into(), host: if d == Dialecto::MySql { Some("%".into()) } else { None }, tipo: TipoCuenta::Rol, ..Default::default() }
    }

    fn sql(d: Dialecto, c: Cambio) -> String {
        let v = sql_cambio(d, &c).unwrap_or_else(|e| panic!("{c:?}: {e}"));
        assert_eq!(v.len(), 1);
        v.into_iter().next().unwrap_or_default()
    }

    fn conjunto(columnas: &[&str], filas: &[&[Option<&str>]]) -> Conjunto {
        Conjunto {
            columnas: columnas.iter().map(|c| c.to_string()).collect(),
            filas: filas.iter().map(|f| f.iter().map(|v| v.map(str::to_string)).collect()).collect(),
        }
    }

    fn permiso(p: &str, ambito: AmbitoPermiso) -> Permiso {
        Permiso { privilegio: p.into(), ambito, estado: EstadoPermiso::Concedido, columnas: vec![] }
    }

    fn tabla(b: &str, t: &str) -> AmbitoPermiso {
        objeto(b, t, TipoObjetoPermiso::Tabla)
    }

    #[test]
    fn crear_y_borrar() {
        for d in AMBOS {
            let mut u = usuario("o'neil", "192.168.1.%");
            u.limite_conexiones = Some(5);
            u.atributos = vec![Atributo::ClaveCaducada, Atributo::Bloqueada];
            assert_eq!(
                sql(d, Cambio::Crear { cuenta: u.clone(), clave: Some("a'b\\c".into()) }),
                "CREATE USER `o'neil`@`192.168.1.%` IDENTIFIED BY 'a''b\\\\c' WITH MAX_USER_CONNECTIONS 5 ACCOUNT LOCK PASSWORD EXPIRE"
            );
            assert_eq!(sql(d, Cambio::Crear { cuenta: usuario("ana", "%"), clave: None }), "CREATE USER `ana`@`%`");
            // Una clave no ASCII nunca lleva N'…'.
            assert_eq!(sql(d, Cambio::Crear { cuenta: usuario("ana", "%"), clave: Some("ñ".into()) }), "CREATE USER `ana`@`%` IDENTIFIED BY 'ñ'");
            assert_eq!(sql(d, Cambio::Borrar(u.clone())), "DROP USER `o'neil`@`192.168.1.%`");
            let mut sin_host = usuario("a`b", "");
            sin_host.host = None;
            assert_eq!(sql(d, Cambio::Borrar(sin_host)), "DROP USER `a``b`@`%`");
            assert!(sql_cambio(d, &Cambio::Crear { cuenta: rol(d, "r"), clave: Some("x".into()) }).is_err());
            let mut su = usuario("x", "%");
            su.atributos = vec![Atributo::Superusuario];
            assert!(matches!(sql_cambio(d, &Cambio::Crear { cuenta: su, clave: None }), Err(Error::NoSoportado { .. })));
            assert!(sql_cambio(d, &Cambio::Crear { cuenta: usuario("", "%"), clave: None }).is_err());
        }
        assert_eq!(sql(Dialecto::MySql, Cambio::Crear { cuenta: rol(Dialecto::MySql, "lectores"), clave: None }), "CREATE ROLE `lectores`@`%`");
        assert_eq!(sql(Dialecto::MariaDb, Cambio::Crear { cuenta: rol(Dialecto::MariaDb, "lectores"), clave: None }), "CREATE ROLE `lectores`");
        assert_eq!(sql(Dialecto::MySql, Cambio::Borrar(rol(Dialecto::MySql, "r"))), "DROP ROLE `r`@`%`");
        assert_eq!(sql(Dialecto::MariaDb, Cambio::Borrar(rol(Dialecto::MariaDb, "r"))), "DROP ROLE `r`");
        let mut public = rol(Dialecto::MariaDb, "PUBLIC");
        public.de_sistema = true;
        assert!(sql_cambio(Dialecto::MariaDb, &Cambio::Borrar(public)).is_err());
    }

    #[test]
    fn renombrar_y_cambiar_host() {
        for d in AMBOS {
            let u = usuario("ana", "localhost");
            assert_eq!(sql(d, Cambio::Renombrar { cuenta: u.clone(), nuevo: "ana@b".into() }), "RENAME USER `ana`@`localhost` TO `ana@b`@`localhost`");
            assert_eq!(sql(d, Cambio::CambiarHost { cuenta: u.clone(), nuevo: "10.%".into() }), "RENAME USER `ana`@`localhost` TO `ana`@`10.%`");
            assert!(sql_cambio(d, &Cambio::CambiarHost { cuenta: u.clone(), nuevo: String::new() }).is_err());
            assert!(sql_cambio(d, &Cambio::Renombrar { cuenta: u, nuevo: " x".into() }).is_err());
        }
        assert_eq!(sql(Dialecto::MySql, Cambio::Renombrar { cuenta: rol(Dialecto::MySql, "r"), nuevo: "s".into() }), "RENAME USER `r`@`%` TO `s`@`%`");
        assert!(matches!(
            sql_cambio(Dialecto::MariaDb, &Cambio::Renombrar { cuenta: rol(Dialecto::MariaDb, "r"), nuevo: "s".into() }),
            Err(Error::NoSoportado { .. })
        ));
        assert!(sql_cambio(Dialecto::MariaDb, &Cambio::CambiarHost { cuenta: rol(Dialecto::MariaDb, "r"), nuevo: "%".into() }).is_err());
    }

    #[test]
    fn clave_atributos_y_limite() {
        for d in AMBOS {
            let u = usuario("ana", "%");
            assert_eq!(sql(d, Cambio::CambiarClave { cuenta: u.clone(), clave: "x'y".into() }), "ALTER USER `ana`@`%` IDENTIFIED BY 'x''y'");
            assert_eq!(sql(d, Cambio::Atributo { cuenta: u.clone(), atributo: Atributo::Bloqueada, activo: true }), "ALTER USER `ana`@`%` ACCOUNT LOCK");
            assert_eq!(sql(d, Cambio::Atributo { cuenta: u.clone(), atributo: Atributo::Bloqueada, activo: false }), "ALTER USER `ana`@`%` ACCOUNT UNLOCK");
            assert_eq!(sql(d, Cambio::Atributo { cuenta: u.clone(), atributo: Atributo::ClaveCaducada, activo: true }), "ALTER USER `ana`@`%` PASSWORD EXPIRE");
            assert!(matches!(sql_cambio(d, &Cambio::Atributo { cuenta: u.clone(), atributo: Atributo::ClaveCaducada, activo: false }), Err(Error::Invalido(_))));
            assert!(matches!(sql_cambio(d, &Cambio::Atributo { cuenta: u.clone(), atributo: Atributo::CrearBases, activo: true }), Err(Error::NoSoportado { .. })));
            assert_eq!(sql(d, Cambio::LimiteConexiones { cuenta: u.clone(), limite: Some(10) }), "ALTER USER `ana`@`%` WITH MAX_USER_CONNECTIONS 10");
            assert_eq!(sql(d, Cambio::LimiteConexiones { cuenta: u.clone(), limite: None }), "ALTER USER `ana`@`%` WITH MAX_USER_CONNECTIONS 0");
            assert!(sql_cambio(d, &Cambio::LimiteConexiones { cuenta: u.clone(), limite: Some(-1) }).is_err());
            assert!(matches!(sql_cambio(d, &Cambio::Caducidad { cuenta: u.clone(), hasta: None }), Err(Error::NoSoportado { .. })));
            assert!(sql_cambio(d, &Cambio::CambiarClave { cuenta: rol(d, "r"), clave: "x".into() }).is_err());
            assert!(sql_cambio(d, &Cambio::AnadirARolDeBase { cuenta: u.clone(), rol: "r".into() }).is_err());
            assert!(sql_cambio(d, &Cambio::CrearUsuarioEnBase { cuenta: u.clone(), usuario: "x".into() }).is_err());
            assert!(sql_cambio(d, &Cambio::BorrarUsuarioEnBase { cuenta: u }).is_err());
        }
        // Los roles de MariaDB no tienen límites ni bloqueo.
        assert!(sql_cambio(Dialecto::MariaDb, &Cambio::LimiteConexiones { cuenta: rol(Dialecto::MariaDb, "r"), limite: Some(1) }).is_err());
        assert_eq!(
            sql(Dialecto::MySql, Cambio::Atributo { cuenta: rol(Dialecto::MySql, "r"), atributo: Atributo::Bloqueada, activo: true }),
            "ALTER USER `r`@`%` ACCOUNT LOCK"
        );
    }

    #[test]
    fn conceder_y_revocar() {
        for d in AMBOS {
            let u = usuario("ana", "%");
            let mut p = permiso("process", AmbitoPermiso::Servidor);
            p.estado = EstadoPermiso::ConDelegacion;
            assert_eq!(sql(d, Cambio::Conceder { cuenta: u.clone(), permiso: p.clone() }), "GRANT PROCESS ON *.* TO `ana`@`%` WITH GRANT OPTION");
            assert_eq!(sql(d, Cambio::Revocar { cuenta: u.clone(), permiso: p.clone() }), "REVOKE PROCESS ON *.* FROM `ana`@`%`");
            assert_eq!(sql(d, Cambio::QuitarDelegacion { cuenta: u.clone(), permiso: p }), "REVOKE GRANT OPTION ON *.* FROM `ana`@`%`");
            let b = permiso("CREATE VIEW", AmbitoPermiso::Base("mi_base".into()));
            assert_eq!(sql(d, Cambio::Conceder { cuenta: u.clone(), permiso: b }), "GRANT CREATE VIEW ON `mi_base`.* TO `ana`@`%`");
            let mut c = permiso("UPDATE", tabla("b", "t`x"));
            c.columnas = vec!["a".into(), "b c".into()];
            assert_eq!(sql(d, Cambio::Conceder { cuenta: u.clone(), permiso: c.clone() }), "GRANT UPDATE (`a`, `b c`) ON `b`.`t``x` TO `ana`@`%`");
            assert_eq!(sql(d, Cambio::Revocar { cuenta: u.clone(), permiso: c }), "REVOKE UPDATE (`a`, `b c`) ON `b`.`t``x` FROM `ana`@`%`");
            let pr = permiso("EXECUTE", objeto("b", "p", TipoObjetoPermiso::Procedimiento));
            assert_eq!(sql(d, Cambio::Conceder { cuenta: u.clone(), permiso: pr }), "GRANT EXECUTE ON PROCEDURE `b`.`p` TO `ana`@`%`");
            let f = permiso("ALTER ROUTINE", objeto("b", "f", TipoObjetoPermiso::Rutina));
            assert_eq!(sql(d, Cambio::QuitarDelegacion { cuenta: u.clone(), permiso: f }), "REVOKE GRANT OPTION ON FUNCTION `b`.`f` FROM `ana`@`%`");
            // Errores.
            let sin_base = permiso("SELECT", AmbitoPermiso::Objeto { base: None, esquema: None, nombre: "t".into(), tipo: TipoObjetoPermiso::Tabla });
            assert!(matches!(sql_cambio(d, &Cambio::Conceder { cuenta: u.clone(), permiso: sin_base }), Err(Error::Invalido(_))));
            let esquema = permiso("SELECT", AmbitoPermiso::Esquema { base: None, esquema: "e".into() });
            assert!(sql_cambio(d, &Cambio::Conceder { cuenta: u.clone(), permiso: esquema }).is_err());
            let mut denegar = permiso("SELECT", AmbitoPermiso::Servidor);
            denegar.estado = EstadoPermiso::Denegado;
            assert!(matches!(sql_cambio(d, &Cambio::Conceder { cuenta: u.clone(), permiso: denegar }), Err(Error::NoSoportado { .. })));
            let raro = permiso("SELECT; DROP", AmbitoPermiso::Servidor);
            assert!(sql_cambio(d, &Cambio::Conceder { cuenta: u.clone(), permiso: raro }).is_err());
            let mut col_base = permiso("SELECT", AmbitoPermiso::Base("b".into()));
            col_base.columnas = vec!["a".into()];
            assert!(sql_cambio(d, &Cambio::Conceder { cuenta: u, permiso: col_base }).is_err());
        }
        let r = rol(Dialecto::MariaDb, "lectores");
        assert_eq!(sql(Dialecto::MariaDb, Cambio::Conceder { cuenta: r, permiso: permiso("SELECT", AmbitoPermiso::Base("b".into())) }), "GRANT SELECT ON `b`.* TO `lectores`");
    }

    #[test]
    fn roles() {
        let u = usuario("ana", "%");
        // A un usuario de MySQL se le dejan sus roles por defecto, para que
        // estén activos al conectar; a un rol, no (no inicia sesión).
        assert_eq!(
            sql_cambio(Dialecto::MySql, &Cambio::AnadirARol { cuenta: u.clone(), rol: "lectores".into() }).unwrap(),
            ["GRANT `lectores`@`%` TO `ana`@`%`", "SET DEFAULT ROLE ALL TO `ana`@`%`"]
        );
        assert_eq!(
            sql_cambio(Dialecto::MySql, &Cambio::AnadirARol { cuenta: u.clone(), rol: "admin@localhost".into() }).unwrap(),
            ["GRANT `admin`@`localhost` TO `ana`@`%`", "SET DEFAULT ROLE ALL TO `ana`@`%`"]
        );
        assert_eq!(sql(Dialecto::MySql, Cambio::AnadirARol { cuenta: rol(Dialecto::MySql, "jefes"), rol: "lectores".into() }), "GRANT `lectores`@`%` TO `jefes`@`%`");
        assert_eq!(sql(Dialecto::MySql, Cambio::QuitarDeRol { cuenta: u.clone(), rol: "a@b@%".into() }), "REVOKE `a@b`@`%` FROM `ana`@`%`");
        assert_eq!(sql(Dialecto::MariaDb, Cambio::AnadirARol { cuenta: u.clone(), rol: "lec@tores".into() }), "GRANT `lec@tores` TO `ana`@`%`");
        assert_eq!(sql(Dialecto::MariaDb, Cambio::QuitarDeRol { cuenta: u.clone(), rol: "lectores".into() }), "REVOKE `lectores` FROM `ana`@`%`");
        assert!(sql_cambio(Dialecto::MySql, &Cambio::AnadirARol { cuenta: u, rol: " ".into() }).is_err());
        // Lo que escribe la lectura se vuelve a leer igual.
        assert_eq!(texto_rol("r", Some("%")), "r");
        assert_eq!(texto_rol("r", Some("localhost")), "r@localhost");
        assert_eq!(texto_rol("a@b", Some("%")), "a@b@%");
    }

    #[test]
    fn privilegios_por_ambito() {
        for d in AMBOS {
            assert!(privilegios(d, &AmbitoPermiso::Servidor).contains(&"SHUTDOWN"));
            assert!(privilegios(d, &AmbitoPermiso::Servidor).contains(&"SELECT"));
            assert!(!privilegios(d, &AmbitoPermiso::Base("b".into())).contains(&"SUPER"));
            assert!(privilegios(d, &tabla("b", "t")).contains(&"SHOW VIEW"));
            assert_eq!(privilegios(d, &objeto("b", "p", TipoObjetoPermiso::Procedimiento)), ["EXECUTE", "ALTER ROUTINE"]);
            assert!(privilegios(d, &AmbitoPermiso::Esquema { base: None, esquema: "e".into() }).is_empty());
            assert!(privilegios(d, &AmbitoPermiso::TodasLasTablas { esquema: "e".into() }).is_empty());
            assert_eq!(atributos(d).len(), 2);
        }
        assert!(privilegios(Dialecto::MySql, &AmbitoPermiso::Servidor).contains(&"CREATE ROLE"));
        assert!(!privilegios(Dialecto::MariaDb, &AmbitoPermiso::Servidor).contains(&"CREATE ROLE"));
    }

    #[test]
    fn leer_cuentas_mariadb() {
        let d = Dialecto::MariaDb;
        assert_eq!(consultas_cuentas(d).len(), 3);
        let usuarios = conjunto(
            &["nombre", "host", "autenticacion", "caducada", "es_rol", "limite"],
            &[
                &[Some("o'ne@l"), Some("10.0.%"), Some("mysql_native_password"), Some("Y"), Some("N"), Some("3")],
                &[Some("root"), Some("localhost"), Some(""), Some("N"), Some("N"), Some("0")],
                &[Some("mariadb.sys"), Some("localhost"), Some("mysql_native_password"), Some("Y"), Some("N"), Some("0")],
                &[Some("lectores"), Some(""), Some(""), Some("N"), Some("Y"), Some("0")],
                &[Some("PUBLIC"), Some(""), Some(""), Some("N"), Some("Y"), Some("0")],
            ],
        );
        let roles = conjunto(&["nombre", "host", "rol"], &[&[Some("o'ne@l"), Some("10.0.%"), Some("lectores")], &[Some("lectores"), Some(""), Some("PUBLIC")]]);
        let bloqueo = conjunto(&["nombre", "host", "bloqueada"], &[&[Some("o'ne@l"), Some("10.0.%"), Some("1")], &[Some("root"), Some("localhost"), None]]);
        let v = crate::usuarios::cuentas_desde(d, &[Some(usuarios), Some(roles), Some(bloqueo)]);
        let nombres: Vec<String> = v.iter().map(id_cuenta).collect();
        assert_eq!(nombres, ["mariadb.sys@localhost", "o'ne@l@10.0.%", "root@localhost", "lectores", "PUBLIC"]);
        let o = &v[1];
        assert!(o.tiene(Atributo::Bloqueada) && o.tiene(Atributo::ClaveCaducada));
        assert_eq!(o.limite_conexiones, Some(3));
        assert_eq!(o.miembro_de, ["lectores"]);
        assert_eq!(o.autenticacion.as_deref(), Some("mysql_native_password"));
        assert!(v[0].de_sistema && !v[2].de_sistema && v[4].de_sistema && !v[3].de_sistema);
        assert!(v[2].atributos.is_empty() && v[2].autenticacion.is_none() && v[2].limite_conexiones.is_none());
        assert_eq!(v[3].tipo, TipoCuenta::Rol);
        assert_eq!(v[3].host, None);
        assert_eq!(v[3].miembro_de, ["PUBLIC"]);
        // Sin las opcionales se sigue teniendo las cuentas.
        let solo = crate::usuarios::cuentas_desde(d, &[Some(conjunto(&["nombre", "host", "es_rol"], &[&[Some("x"), Some("%"), Some("N")]])), None, None]);
        assert_eq!(solo.len(), 1);
        assert!(crate::usuarios::cuentas_desde(d, &[None]).is_empty());
    }

    #[test]
    fn leer_cuentas_mysql() {
        let d = Dialecto::MySql;
        assert_eq!(consultas_cuentas(d).len(), 2);
        let c = ["nombre", "host", "autenticacion", "bloqueada", "caducada", "limite", "sin_clave"];
        let usuarios = conjunto(
            &c,
            &[
                &[Some("ana"), Some("%"), Some("caching_sha2_password"), Some("N"), Some("N"), Some("0"), Some("N")],
                &[Some("mysql.sys"), Some("localhost"), Some("caching_sha2_password"), Some("Y"), Some("N"), Some("0"), Some("N")],
                // Rol sin miembros: se reconoce por estar bloqueado y sin contraseña.
                &[Some("vacío"), Some("%"), Some("caching_sha2_password"), Some("Y"), Some("Y"), Some("0"), Some("Y")],
                // Rol con host y con contraseña: lo dice role_edges.
                &[Some("admin"), Some("localhost"), Some("caching_sha2_password"), Some("N"), Some("N"), Some("0"), Some("N")],
                &[Some("r@x"), Some("%"), Some("caching_sha2_password"), Some("Y"), Some("Y"), Some("0"), Some("Y")],
            ],
        );
        let aristas = conjunto(
            &["rol", "rol_host", "nombre", "host"],
            &[&[Some("admin"), Some("localhost"), Some("ana"), Some("%")], &[Some("r@x"), Some("%"), Some("ana"), Some("%")]],
        );
        let v = crate::usuarios::cuentas_desde(d, &[Some(usuarios), Some(aristas)]);
        let ana = v.iter().find(|c| c.nombre == "ana").unwrap();
        assert_eq!(ana.tipo, TipoCuenta::Usuario);
        assert_eq!(ana.miembro_de, ["admin@localhost", "r@x@%"]);
        let admin = v.iter().find(|c| c.nombre == "admin").unwrap();
        assert_eq!(admin.tipo, TipoCuenta::Rol);
        let vacio = v.iter().find(|c| c.nombre == "vacío").unwrap();
        assert_eq!(vacio.tipo, TipoCuenta::Rol);
        assert!(vacio.atributos.is_empty());
        assert!(v.iter().find(|c| c.nombre == "mysql.sys").unwrap().de_sistema);
        // Los roles leídos se vuelven a escribir igual.
        for r in &ana.miembro_de {
            sql(d, Cambio::QuitarDeRol { cuenta: ana.clone(), rol: r.clone() });
        }
        assert_eq!(sql(d, Cambio::QuitarDeRol { cuenta: ana.clone(), rol: ana.miembro_de[1].clone() }), "REVOKE `r@x`@`%` FROM `ana`@`%`");
    }

    #[test]
    fn leer_permisos() {
        for d in AMBOS {
            let cuenta = usuario("o'ne@l", "10.0.%");
            let q = consultas_permisos(d, &cuenta);
            assert_eq!(q.len(), 6);
            assert!(q[0].sql.contains("GRANTEE = '''o''ne@l''@''10.0.%'''"), "{}", q[0].sql);
            assert!(q[4].opcional && q[4].sql.contains("User = 'o''ne@l' AND Host = '10.0.%'"));
            let r = consultas_permisos(d, &rol(Dialecto::MariaDb, "lectores"));
            assert!(r[0].sql.contains("'''lectores''@'''"));
            assert!(r[4].sql.contains("Host = ''"));
            let servidor = conjunto(
                &["privilegio", "delegable"],
                &[&[Some("RELOAD"), Some("YES")], &[Some("USAGE"), Some("NO")], &[Some("BINLOG MONITOR"), Some("NO")]],
            );
            let bases = conjunto(&["base", "privilegio", "delegable"], &[&[Some("b%_x"), Some("SELECT"), Some("NO")]]);
            let tablas = conjunto(
                &["base", "objeto", "privilegio", "delegable", "tipo"],
                &[&[Some("b"), Some("v"), Some("SELECT"), Some("NO"), Some("VIEW")], &[Some("b"), Some("borrada"), Some("DELETE"), Some("NO"), None]],
            );
            let columnas = conjunto(
                &["base", "objeto", "columna", "privilegio", "delegable", "tipo"],
                &[
                    &[Some("b"), Some("t"), Some("a"), Some("SELECT"), Some("YES"), Some("BASE TABLE")],
                    &[Some("b"), Some("t"), Some("b'c"), Some("SELECT"), Some("YES"), Some("BASE TABLE")],
                    &[Some("b"), Some("t"), Some("a"), Some("UPDATE"), Some("YES"), Some("BASE TABLE")],
                ],
            );
            let rutinas = conjunto(
                &["base", "objeto", "tipo", "privilegios"],
                &[&[Some("b"), Some("p"), Some("PROCEDURE"), Some("Execute,Alter Routine,Grant")], &[Some("b"), Some("f"), Some("FUNCTION"), Some("Execute")]],
            );
            let v = crate::usuarios::permisos_desde(d, &cuenta, None, &[Some(servidor), Some(bases), Some(tablas), Some(columnas), Some(rutinas)]);
            let texto: Vec<String> = v
                .iter()
                .map(|p| format!("{} {} {:?} {}", p.privilegio, p.ambito.texto(), p.estado, p.columnas.join("|")).trim_end().to_string())
                .collect();
            let monitor = if d == Dialecto::MariaDb { "REPLICATION CLIENT" } else { "BINLOG MONITOR" };
            let mut esperado = vec![format!("{monitor} Todo el servidor Concedido"), "RELOAD Todo el servidor ConDelegacion".into()];
            esperado.sort();
            esperado.extend(
                [
                    "SELECT Base b%_x Concedido",
                    "DELETE b.borrada Concedido",
                    "EXECUTE b.f Concedido",
                    "ALTER ROUTINE b.p ConDelegacion",
                    "EXECUTE b.p ConDelegacion",
                    "SELECT b.t ConDelegacion a|b'c",
                    "UPDATE b.t ConDelegacion a",
                    "SELECT b.v Concedido",
                ]
                .map(String::from),
            );
            assert_eq!(texto, esperado);
            assert!(matches!(&v.iter().find(|p| p.ambito.texto() == "b.v").unwrap().ambito, AmbitoPermiso::Objeto { tipo: TipoObjetoPermiso::Vista, .. }));
            assert!(matches!(&v.iter().find(|p| p.ambito.texto() == "b.p").unwrap().ambito, AmbitoPermiso::Objeto { tipo: TipoObjetoPermiso::Procedimiento, .. }));
            // Sin la consulta opcional de rutinas.
            assert!(crate::usuarios::permisos_desde(d, &cuenta, None, &[None, None, None, None, None]).is_empty());
        }
    }

    #[test]
    fn script_de_diferencias() {
        for d in AMBOS {
            let base = AmbitoPermiso::Base("tienda".into());
            let mut select = permiso("SELECT", base.clone());
            select.estado = EstadoPermiso::ConDelegacion;
            let antes = DetalleCuenta {
                cuenta: Cuenta { nombre: "ana".into(), host: Some("%".into()), atributos: vec![Atributo::Bloqueada], miembro_de: vec!["lectores".into()], ..Default::default() },
                permisos: vec![select, permiso("DELETE", base.clone())],
            };
            let mut despues = antes.clone();
            despues.cuenta.nombre = "ana2".into();
            despues.cuenta.host = Some("localhost".into());
            despues.cuenta.poner(Atributo::Bloqueada, false);
            despues.cuenta.limite_conexiones = Some(4);
            despues.cuenta.miembro_de = vec!["escritores".into()];
            let mut col = permiso("UPDATE", tabla("tienda", "pedidos"));
            col.columnas = vec!["estado".into()];
            despues.permisos = vec![permiso("SELECT", base.clone()), permiso("INSERT", base.clone()), col];
            let script = sql_cambios(d, &diferencias(&antes, &despues, Some("n'ueva"))).unwrap();
            let rol = |r: &str| if d == Dialecto::MySql { format!("`{r}`@`%`") } else { format!("`{r}`") };
            let por_defecto = if d == Dialecto::MySql { "SET DEFAULT ROLE ALL TO `ana2`@`localhost`;\n" } else { "" };
            let esperado = format!(
                "RENAME USER `ana`@`%` TO `ana2`@`%`;\n\
                 RENAME USER `ana2`@`%` TO `ana2`@`localhost`;\n\
                 ALTER USER `ana2`@`localhost` ACCOUNT UNLOCK;\n\
                 ALTER USER `ana2`@`localhost` IDENTIFIED BY 'n''ueva';\n\
                 ALTER USER `ana2`@`localhost` WITH MAX_USER_CONNECTIONS 4;\n\
                 REVOKE {} FROM `ana2`@`localhost`;\n\
                 GRANT {} TO `ana2`@`localhost`;\n\
                 {por_defecto}\
                 REVOKE GRANT OPTION ON `tienda`.* FROM `ana2`@`localhost`;\n\
                 REVOKE DELETE ON `tienda`.* FROM `ana2`@`localhost`;\n\
                 GRANT INSERT ON `tienda`.* TO `ana2`@`localhost`;\n\
                 GRANT UPDATE (`estado`) ON `tienda`.`pedidos` TO `ana2`@`localhost`;\n",
                rol("lectores"),
                rol("escritores")
            );
            assert_eq!(script, esperado);
            // Crear con todo.
            let nueva = DetalleCuenta { cuenta: usuario("luis", "%"), permisos: vec![permiso("SELECT", AmbitoPermiso::Servidor)] };
            let script = sql_cambios(d, &cambios_crear(&nueva, Some("x"))).unwrap();
            assert_eq!(script, "CREATE USER `luis`@`%` IDENTIFIED BY 'x';\nGRANT SELECT ON *.* TO `luis`@`%`;\n");
        }
    }

    #[test]
    fn mysql_84() {
        // Contraseña nueva de una cuenta con mysql_native_password (desactivado en 8.4).
        let mut vieja = usuario("ana", "%");
        vieja.autenticacion = Some("mysql_native_password".into());
        assert_eq!(
            sql(Dialecto::MySql, Cambio::CambiarClave { cuenta: vieja.clone(), clave: "x".into() }),
            "ALTER USER `ana`@`%` IDENTIFIED WITH caching_sha2_password BY 'x'"
        );
        assert_eq!(sql(Dialecto::MariaDb, Cambio::CambiarClave { cuenta: vieja, clave: "x".into() }), "ALTER USER `ana`@`%` IDENTIFIED BY 'x'");
        let mut nueva = usuario("ana", "%");
        nueva.autenticacion = Some("caching_sha2_password".into());
        assert_eq!(sql(Dialecto::MySql, Cambio::CambiarClave { cuenta: nueva, clave: "x".into() }), "ALTER USER `ana`@`%` IDENTIFIED BY 'x'");
        // Rol nuevo con límite de conexiones.
        let mut r = rol(Dialecto::MySql, "r");
        r.limite_conexiones = Some(5);
        assert_eq!(
            sql_cambio(Dialecto::MySql, &Cambio::Crear { cuenta: r.clone(), clave: None }).unwrap(),
            ["CREATE ROLE `r`@`%`", "ALTER USER `r`@`%` WITH MAX_USER_CONNECTIONS 5"]
        );
        r.limite_conexiones = None;
        assert_eq!(sql(Dialecto::MySql, Cambio::Crear { cuenta: r, clave: None }), "CREATE ROLE `r`@`%`");
    }

    #[test]
    fn delegacion_de_privilegios_dinamicos_de_mysql() {
        let d = Dialecto::MySql;
        let con = |p: &str, e: EstadoPermiso| Permiso { estado: e, ..permiso(p, AmbitoPermiso::Servidor) };
        let antes = DetalleCuenta {
            cuenta: usuario("ana", "%"),
            permisos: vec![con("SELECT", EstadoPermiso::Concedido), con("BACKUP_ADMIN", EstadoPermiso::ConDelegacion)],
        };
        // Abrir y guardar sin tocar nada no cambia nada (antes daba
        // SELECT … WITH GRANT OPTION).
        assert!(diferencias_en(d, &antes, &antes, None).is_empty());
        let mut ajustado = antes.clone();
        ajustar_delegacion(d, &antes, &mut ajustado);
        assert_eq!(ajustado.permisos, antes.permisos);
        // Quitar la delegación de un dinámico: solo a él.
        let mut despues = antes.clone();
        despues.permisos[1].estado = EstadoPermiso::Concedido;
        assert_eq!(
            sql_cambios(d, &diferencias_en(d, &antes, &despues, None)).unwrap(),
            "REVOKE BACKUP_ADMIN ON *.* FROM `ana`@`%`;\nGRANT BACKUP_ADMIN ON *.* TO `ana`@`%`;\n"
        );
        // Quitar la de los estáticos deja la del dinámico, que se vuelve a dar.
        let antes = DetalleCuenta {
            cuenta: usuario("ana", "%"),
            permisos: vec![con("SELECT", EstadoPermiso::ConDelegacion), con("PROCESS", EstadoPermiso::ConDelegacion), con("BACKUP_ADMIN", EstadoPermiso::ConDelegacion)],
        };
        let mut despues = antes.clone();
        despues.permisos[0].estado = EstadoPermiso::Concedido;
        let mut esperado = despues.clone();
        ajustar_delegacion(d, &antes, &mut esperado);
        assert_eq!(esperado.permisos[1].estado, EstadoPermiso::Concedido);
        assert_eq!(esperado.permisos[2].estado, EstadoPermiso::ConDelegacion);
        assert_eq!(
            sql_cambios(d, &diferencias_en(d, &antes, &despues, None)).unwrap(),
            "REVOKE GRANT OPTION ON *.* FROM `ana`@`%`;\nGRANT BACKUP_ADMIN ON *.* TO `ana`@`%` WITH GRANT OPTION;\n"
        );
        // En MariaDB todo el servidor comparte la delegación, como siempre.
        let antes = DetalleCuenta {
            cuenta: usuario("ana", "%"),
            permisos: vec![con("SELECT", EstadoPermiso::Concedido), con("BINLOG ADMIN", EstadoPermiso::ConDelegacion)],
        };
        let mut ajustado = antes.clone();
        ajustar_delegacion(Dialecto::MariaDb, &antes, &mut ajustado);
        assert!(ajustado.permisos.iter().all(|p| p.estado == EstadoPermiso::ConDelegacion));
    }

    #[test]
    fn comodines_de_base_y_globales_de_roles() {
        assert_eq!(escapar_comodines("mi_base%1"), "mi\\_base\\%1");
        assert_eq!(quitar_escape("mi\\_base\\%1"), "mi_base%1");
        assert_eq!(quitar_escape("ventas_%"), "ventas_%");
        assert_eq!(quitar_escape(&escapar_comodines("a\\b_c")), "a\\b_c");
        // Lo leído se escribe tal cual; lo elegido en la lista llega escapado.
        assert_eq!(nivel(Dialecto::MariaDb, &AmbitoPermiso::Base("dbc_1".into())).unwrap(), "`dbc_1`.*");
        assert_eq!(nivel(Dialecto::MariaDb, &AmbitoPermiso::Base(escapar_comodines("dbc_1"))).unwrap(), "`dbc\\_1`.*");
        assert_eq!(
            globales_de_show_grants("GRANT RELOAD, PROCESS ON *.* TO `r` WITH GRANT OPTION", "`r`"),
            Some((vec!["RELOAD".to_string(), "PROCESS".to_string()], true))
        );
        // Línea de un rol concedido al leído: no es suya.
        assert_eq!(globales_de_show_grants("GRANT PROCESS ON *.* TO `hijo` WITH GRANT OPTION", "`r`"), None);
        assert_eq!(globales_de_show_grants("GRANT SELECT ON `b`.* TO `r`", "`r`"), None);
        assert_eq!(globales_de_show_grants("GRANT `lectores` TO `ana`@`%`", "`ana`@`%`"), None);
    }
}
