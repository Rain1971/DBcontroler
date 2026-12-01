//! Usuarios (roles) y permisos de PostgreSQL (12 en adelante).
//!
//! En PostgreSQL todo son roles: un «usuario» es un rol con `LOGIN`. Los
//! roles predefinidos (`pg_read_all_data`, `pg_monitor`…) no se crean ni se
//! borran: solo se dan a otros roles.
//!
//! Los permisos se leen de las ACL de los catálogos con `aclexplode`. Solo
//! se muestran las ACL explícitas: los permisos implícitos del propietario
//! sobre sus objetos y lo concedido a `PUBLIC` no son del rol y no se
//! pueden revocar desde aquí, así que no aparecen. Los esquemas y objetos
//! son siempre los de la base de la conexión (en PostgreSQL un `GRANT` solo
//! alcanza a la base actual), por eso sus ámbitos no llevan base.

use super::*;

const D: Dialecto = Dialecto::Postgres;

const ATRIBUTOS: &[InfoAtributo] = &[
    InfoAtributo {
        atributo: Atributo::Entrar,
        etiqueta: "Puede iniciar sesión",
        explicacion: "Sin esto es un rol que solo sirve para agrupar permisos y dárselos a otros (LOGIN).",
        solo_usuarios: false,
    },
    InfoAtributo {
        atributo: Atributo::Superusuario,
        etiqueta: "Superusuario",
        explicacion: "Se salta todas las comprobaciones de permisos: puede hacer cualquier cosa en el servidor (SUPERUSER).",
        solo_usuarios: false,
    },
    InfoAtributo {
        atributo: Atributo::CrearBases,
        etiqueta: "Puede crear bases de datos",
        explicacion: "Puede crear bases de datos nuevas, de las que será propietario (CREATEDB).",
        solo_usuarios: false,
    },
    InfoAtributo {
        atributo: Atributo::CrearRoles,
        etiqueta: "Puede crear roles",
        explicacion: "Puede crear, modificar y borrar otros roles y darles pertenencia a roles (CREATEROLE).",
        solo_usuarios: false,
    },
    InfoAtributo {
        atributo: Atributo::Heredar,
        etiqueta: "Hereda los permisos de sus roles",
        explicacion: "Usa directamente los permisos de los roles de los que es miembro; sin esto tiene que cambiar de rol con SET ROLE (INHERIT).",
        solo_usuarios: false,
    },
    InfoAtributo {
        atributo: Atributo::Replicacion,
        etiqueta: "Replicación",
        explicacion: "Puede conectarse en modo de replicación y crear o borrar ranuras de replicación (REPLICATION).",
        solo_usuarios: false,
    },
    InfoAtributo {
        atributo: Atributo::SaltarSeguridadFilas,
        etiqueta: "Se salta la seguridad por filas",
        explicacion: "Las políticas de seguridad por filas no le afectan: ve y modifica todas las filas (BYPASSRLS).",
        solo_usuarios: false,
    },
];

pub(super) fn atributos() -> &'static [InfoAtributo] {
    ATRIBUTOS
}

/// Palabra clave de un atributo en `CREATE ROLE` y `ALTER ROLE`, activo e
/// inactivo.
fn palabra_atributo(a: Atributo) -> Option<(&'static str, &'static str)> {
    Some(match a {
        Atributo::Superusuario => ("SUPERUSER", "NOSUPERUSER"),
        Atributo::CrearBases => ("CREATEDB", "NOCREATEDB"),
        Atributo::CrearRoles => ("CREATEROLE", "NOCREATEROLE"),
        Atributo::Entrar => ("LOGIN", "NOLOGIN"),
        Atributo::Replicacion => ("REPLICATION", "NOREPLICATION"),
        Atributo::SaltarSeguridadFilas => ("BYPASSRLS", "NOBYPASSRLS"),
        Atributo::Heredar => ("INHERIT", "NOINHERIT"),
        Atributo::Bloqueada | Atributo::ClaveCaducada | Atributo::PoliticaClaves | Atributo::CaducidadClaves => return None,
    })
}

const TABLA: &[&str] = &["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE", "REFERENCES", "TRIGGER"];

/// `MAINTAIN` (PostgreSQL 17) no se ofrece: concederlo falla en las
/// versiones anteriores. Si ya está concedido, se lee y se muestra igual.
pub(super) fn privilegios(ambito: &AmbitoPermiso) -> &'static [&'static str] {
    match ambito {
        AmbitoPermiso::Servidor => &[],
        AmbitoPermiso::Base(_) => &["CONNECT", "CREATE", "TEMPORARY"],
        AmbitoPermiso::Esquema { .. } => &["USAGE", "CREATE"],
        AmbitoPermiso::TodasLasTablas { .. } => TABLA,
        AmbitoPermiso::Objeto { tipo, .. } => match tipo {
            TipoObjetoPermiso::Tabla | TipoObjetoPermiso::Vista => TABLA,
            TipoObjetoPermiso::Secuencia => &["USAGE", "SELECT", "UPDATE"],
            TipoObjetoPermiso::Rutina | TipoObjetoPermiso::Procedimiento => &["EXECUTE"],
        },
    }
}

/// Roles con sus atributos y pertenencias a otros roles. `rolvaliduntil`
/// va como texto, tal como lo escribe el servidor.
pub(super) fn consultas_cuentas() -> Vec<ConsultaLectura> {
    vec![
        ConsultaLectura {
            sql: "SELECT r.rolname AS nombre, r.rolsuper AS superusuario, r.rolinherit AS heredar, \
                  r.rolcreaterole AS crear_roles, r.rolcreatedb AS crear_bases, r.rolcanlogin AS entrar, \
                  r.rolreplication AS replicacion, r.rolbypassrls AS saltar_rls, \
                  r.rolconnlimit::text AS limite, r.rolvaliduntil::text AS caduca \
                  FROM pg_catalog.pg_roles r ORDER BY r.rolname"
                .into(),
            opcional: false,
        },
        // Desde PostgreSQL 16 puede haber varias filas por pertenencia (una
        // por quien la concedió): DISTINCT.
        ConsultaLectura {
            sql: "SELECT DISTINCT m.rolname AS miembro, g.rolname AS rol \
                  FROM pg_catalog.pg_auth_members a \
                  JOIN pg_catalog.pg_roles m ON m.oid = a.member \
                  JOIN pg_catalog.pg_roles g ON g.oid = a.roleid \
                  ORDER BY 1, 2"
                .into(),
            opcional: false,
        },
    ]
}

pub(super) fn cuentas_desde(conjuntos: &[Option<Conjunto>]) -> Vec<Cuenta> {
    let Some(Some(roles)) = conjuntos.first() else {
        return Vec::new();
    };
    let mut v: Vec<Cuenta> = Vec::new();
    for f in &roles.filas {
        let Some(nombre) = roles.valor(f, "nombre") else { continue };
        let fijo = nombre.starts_with("pg_");
        let mut c = Cuenta {
            nombre: nombre.to_string(),
            tipo: if fijo {
                TipoCuenta::RolFijo
            } else if roles.si(f, "entrar") {
                TipoCuenta::Usuario
            } else {
                TipoCuenta::Rol
            },
            de_sistema: fijo,
            ..Default::default()
        };
        for (columna, a) in [
            ("superusuario", Atributo::Superusuario),
            ("crear_bases", Atributo::CrearBases),
            ("crear_roles", Atributo::CrearRoles),
            ("entrar", Atributo::Entrar),
            ("replicacion", Atributo::Replicacion),
            ("saltar_rls", Atributo::SaltarSeguridadFilas),
            ("heredar", Atributo::Heredar),
        ] {
            if roles.si(f, columna) {
                c.atributos.push(a);
            }
        }
        c.limite_conexiones = roles.valor(f, "limite").and_then(|x| x.trim().parse::<i64>().ok()).filter(|n| *n >= 0);
        // 'infinity' es lo mismo que no tener fecha.
        c.caduca = roles.valor(f, "caduca").filter(|x| !x.trim().is_empty() && !x.trim().eq_ignore_ascii_case("infinity")).map(str::to_string);
        v.push(c);
    }
    if let Some(Some(m)) = conjuntos.get(1) {
        for f in &m.filas {
            let (Some(miembro), Some(rol)) = (m.valor(f, "miembro"), m.valor(f, "rol")) else { continue };
            if let Some(c) = v.iter_mut().find(|c| c.nombre == miembro)
                && !c.miembro_de.iter().any(|r| r == rol)
            {
                c.miembro_de.push(rol.to_string());
            }
        }
    }
    v
}

/// Esquemas del sistema, cuyos permisos no se muestran.
const SIN_SISTEMA: &str = "n.nspname NOT IN ('pg_catalog', 'information_schema') \
                           AND n.nspname NOT LIKE 'pg\\_toast%' AND n.nspname NOT LIKE 'pg\\_temp\\_%'";

/// Consultas de permisos, en este orden: bases, esquemas, tablas, vistas y
/// secuencias, rutinas y columnas. Todas devuelven `privilegio` y
/// `delegable`; quedan fuera los permisos del rol sobre lo que es suyo.
pub(super) fn consultas_permisos(cuenta: &Cuenta) -> Vec<ConsultaLectura> {
    let rol = format!("(SELECT oid FROM pg_catalog.pg_roles WHERE rolname = {})", D.literal_texto(&cuenta.nombre));
    let consulta = |sql: String| ConsultaLectura { sql, opcional: false };
    vec![
        consulta(format!(
            "SELECT d.datname AS base, a.privilege_type AS privilegio, a.is_grantable AS delegable \
             FROM pg_catalog.pg_database d, pg_catalog.aclexplode(d.datacl) a \
             WHERE a.grantee = {rol} AND a.grantee <> d.datdba"
        )),
        consulta(format!(
            "SELECT n.nspname AS esquema, a.privilege_type AS privilegio, a.is_grantable AS delegable \
             FROM pg_catalog.pg_namespace n, pg_catalog.aclexplode(n.nspacl) a \
             WHERE a.grantee = {rol} AND a.grantee <> n.nspowner AND {SIN_SISTEMA}"
        )),
        consulta(format!(
            "SELECT n.nspname AS esquema, c.relname AS nombre, c.relkind::text AS clase, \
             a.privilege_type AS privilegio, a.is_grantable AS delegable \
             FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace, \
             pg_catalog.aclexplode(c.relacl) a \
             WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f', 'S') AND a.grantee = {rol} \
             AND a.grantee <> c.relowner AND {SIN_SISTEMA}"
        )),
        // El nombre con la firma, como regprocedure pero sin el esquema
        // (regprocedure lo añade cuando el esquema no está en search_path).
        consulta(format!(
            "SELECT n.nspname AS esquema, \
             pg_catalog.quote_ident(p.proname) || '(' || coalesce((SELECT pg_catalog.string_agg(pg_catalog.format_type(t.oid, NULL), ', ' ORDER BY t.i) \
             FROM unnest(p.proargtypes::oid[]) WITH ORDINALITY AS t(oid, i)), '') || ')' AS nombre, \
             a.privilege_type AS privilegio, a.is_grantable AS delegable \
             FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace, \
             pg_catalog.aclexplode(p.proacl) a \
             WHERE a.grantee = {rol} AND a.grantee <> p.proowner AND {SIN_SISTEMA}"
        )),
        consulta(format!(
            "SELECT n.nspname AS esquema, c.relname AS nombre, c.relkind::text AS clase, t.attname AS columna, \
             a.privilege_type AS privilegio, a.is_grantable AS delegable \
             FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
             JOIN pg_catalog.pg_attribute t ON t.attrelid = c.oid AND t.attnum > 0 AND NOT t.attisdropped, \
             pg_catalog.aclexplode(t.attacl) a \
             WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND a.grantee = {rol} \
             AND a.grantee <> c.relowner AND {SIN_SISTEMA} \
             ORDER BY t.attnum"
        )),
    ]
}

fn tipo_relacion(clase: &str) -> TipoObjetoPermiso {
    match clase {
        "v" | "m" => TipoObjetoPermiso::Vista,
        "S" => TipoObjetoPermiso::Secuencia,
        _ => TipoObjetoPermiso::Tabla,
    }
}

pub(super) fn permisos_desde(_cuenta: &Cuenta, conjuntos: &[Option<Conjunto>]) -> Vec<Permiso> {
    let mut v: Vec<Permiso> = Vec::new();
    let estado = |c: &Conjunto, f: &[Option<String>]| if c.si(f, "delegable") { EstadoPermiso::ConDelegacion } else { EstadoPermiso::Concedido };
    let objeto = |c: &Conjunto, f: &[Option<String>], tipo: TipoObjetoPermiso| -> Option<AmbitoPermiso> {
        Some(AmbitoPermiso::Objeto { base: None, esquema: Some(c.valor(f, "esquema")?.to_string()), nombre: c.valor(f, "nombre")?.to_string(), tipo })
    };
    for (i, c) in conjuntos.iter().enumerate() {
        let Some(c) = c else { continue };
        for f in &c.filas {
            let Some(privilegio) = c.valor(f, "privilegio") else { continue };
            let ambito = match i {
                0 => c.valor(f, "base").map(|b| AmbitoPermiso::Base(b.to_string())),
                1 => c.valor(f, "esquema").map(|e| AmbitoPermiso::Esquema { base: None, esquema: e.to_string() }),
                2 | 4 => objeto(c, f, tipo_relacion(c.valor(f, "clase").unwrap_or("r"))),
                3 => objeto(c, f, TipoObjetoPermiso::Rutina),
                _ => None,
            };
            let Some(ambito) = ambito else { continue };
            let p = Permiso { privilegio: privilegio.to_uppercase(), ambito, estado: estado(c, f), columnas: Vec::new() };
            if i == 4 {
                // Columnas: un permiso por privilegio y estado con todas sus
                // columnas.
                let Some(col) = c.valor(f, "columna") else { continue };
                if let Some(q) = v.iter_mut().find(|q| !q.columnas.is_empty() && q.privilegio == p.privilegio && q.ambito == p.ambito && q.estado == p.estado) {
                    q.columnas.push(col.to_string());
                } else {
                    v.push(Permiso { columnas: vec![col.to_string()], ..p });
                }
            } else {
                v.push(p);
            }
        }
    }
    v
}

fn rol(nombre: &str) -> String {
    D.citar(nombre)
}

/// Comprueba que el privilegio son solo palabras clave (`SELECT`,
/// `ALL PRIVILEGES`…), porque se escribe tal cual en el SQL.
fn privilegio(p: &Permiso) -> Result<String> {
    let s = p.privilegio.trim().to_uppercase();
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_uppercase() || c == ' ') {
        return Err(Error::Invalido(format!("Privilegio no válido: {}", p.privilegio)));
    }
    let mut s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if !p.columnas.is_empty() {
        let columnas: Vec<String> = p.columnas.iter().map(|c| D.citar(c)).collect();
        s = format!("{s} ({})", columnas.join(", "));
    }
    Ok(s)
}

/// Lo que va tras `ON` en `GRANT` y `REVOKE`. La base de los esquemas y
/// objetos no se escribe: en PostgreSQL solo se alcanza la base actual.
fn objeto_grant(p: &Permiso) -> Result<String> {
    let columnas = !p.columnas.is_empty();
    let calificado = |esquema: &Option<String>, nombre: String| match esquema.as_deref().filter(|e| !e.is_empty()) {
        Some(e) => format!("{}.{nombre}", D.citar(e)),
        None => nombre,
    };
    let s = match &p.ambito {
        AmbitoPermiso::Servidor => return Err(Error::NoSoportado { operacion: "permisos de todo el servidor (se dan con los atributos del rol)".into(), dialecto: D }),
        AmbitoPermiso::Base(_) | AmbitoPermiso::Esquema { .. } | AmbitoPermiso::TodasLasTablas { .. } if columnas => {
            return Err(Error::Invalido("Los permisos por columna solo se dan sobre una tabla o una vista".into()));
        }
        AmbitoPermiso::Base(b) => format!("DATABASE {}", D.citar(b)),
        AmbitoPermiso::Esquema { esquema, .. } => format!("SCHEMA {}", D.citar(esquema)),
        AmbitoPermiso::TodasLasTablas { esquema } => format!("ALL TABLES IN SCHEMA {}", D.citar(esquema)),
        AmbitoPermiso::Objeto { esquema, nombre, tipo, .. } => match tipo {
            TipoObjetoPermiso::Tabla | TipoObjetoPermiso::Vista => format!("TABLE {}", calificado(esquema, D.citar(nombre))),
            TipoObjetoPermiso::Secuencia | TipoObjetoPermiso::Rutina | TipoObjetoPermiso::Procedimiento if columnas => {
                return Err(Error::Invalido("Los permisos por columna solo se dan sobre una tabla o una vista".into()));
            }
            TipoObjetoPermiso::Secuencia => format!("SEQUENCE {}", calificado(esquema, D.citar(nombre))),
            // El nombre ya trae la firma con sus citas, como lo da la
            // lectura: `calcular(integer, text)`. ROUTINE vale para
            // funciones, procedimientos y agregados.
            TipoObjetoPermiso::Rutina | TipoObjetoPermiso::Procedimiento => format!("ROUTINE {}", calificado(esquema, nombre.clone())),
        },
    };
    Ok(s)
}

fn no_soportado(operacion: &str) -> Error {
    Error::NoSoportado { operacion: operacion.into(), dialecto: D }
}

fn no_fijo(c: &Cuenta, que: &str) -> Result<()> {
    if c.tipo == TipoCuenta::RolFijo {
        return Err(Error::Invalido(format!("{} es un rol predefinido de PostgreSQL: no se puede {que}", c.nombre)));
    }
    Ok(())
}

/// Fecha de `VALID UNTIL`: `None` es `'infinity'` (no caduca).
fn hasta(h: Option<&str>) -> String {
    D.literal_texto(h.map(str::trim).filter(|h| !h.is_empty()).unwrap_or("infinity"))
}

fn limite(l: Option<i64>) -> Result<i64> {
    match l {
        None => Ok(-1),
        Some(n) if n >= 0 => Ok(n),
        Some(n) => Err(Error::Invalido(format!("Límite de conexiones no válido: {n}"))),
    }
}

/// Sentencias de un cambio.
///
/// Notas sobre el comportamiento del servidor:
/// - Al renombrar un rol, PostgreSQL borra su contraseña si estaba cifrada
///   con MD5 (el nombre forma parte del cifrado): hay que volver a ponerla.
///   Con SCRAM-SHA-256 se conserva.
/// - `DROP ROLE` falla si el rol es propietario de objetos o tiene permisos
///   concedidos en alguna base; antes hay que pasarlos a otro rol
///   (`REASSIGN OWNED`) o quitarlos (`DROP OWNED`) en cada base.
/// - `REVOKE` solo quita lo que concedió quien lo ejecuta (o, si es
///   superusuario, el propietario del objeto); y quitar la delegación
///   falla si el rol ya ha dado ese permiso a otros.
/// Quita la pertenencia a un rol. Desde PostgreSQL 16 cada pertenencia
/// recuerda quién la concedió y `REVOKE` sin más solo quita la que dio
/// quien lo ejecuta (con un aviso, sin error): se quitan las de todos los
/// que la concedieron con `GRANTED BY`. En versiones anteriores basta con
/// `REVOKE`.
fn quitar_de_rol(r: &str, miembro: &str) -> String {
    // Marca del bloque $…$ que no aparezca en los nombres.
    let mut marca = String::from("dbc");
    while r.contains(&format!("${marca}$")) || miembro.contains(&format!("${marca}$")) {
        marca.push('x');
    }
    let (lr, lm) = (D.literal_texto(r), D.literal_texto(miembro));
    format!(
        "DO ${marca}$\nDECLARE g text;\nBEGIN\n  IF current_setting('server_version_num')::int < 160000 THEN\n    \
         EXECUTE format('REVOKE %I FROM %I', {lr}, {lm});\n  ELSE\n    \
         FOR g IN SELECT gr.rolname FROM pg_auth_members m JOIN pg_roles r ON r.oid = m.roleid JOIN pg_roles u ON u.oid = m.member \
         JOIN pg_roles gr ON gr.oid = m.grantor WHERE r.rolname = {lr} AND u.rolname = {lm} LOOP\n      \
         EXECUTE format('REVOKE %I FROM %I GRANTED BY %I', {lr}, {lm}, g);\n    END LOOP;\n  END IF;\nEND\n${marca}$"
    )
}

/// Contraseña para `PASSWORD '…'`: el verificador SCRAM-SHA-256 calculado
/// aquí, como hace `\password` de psql, para que la contraseña no viaje
/// ni quede en claro en el registro del servidor si la sentencia falla o
/// si se registran las sentencias. PostgreSQL guarda el verificador tal
/// cual. Las contraseñas con caracteres no ASCII se mandan como texto: el
/// servidor les aplica SASLprep, que aquí no se reproduce.
fn clave_para_enviar(clave: &str) -> String {
    if !clave.is_ascii() {
        return D.literal_texto(clave);
    }
    let mut sal = [0u8; 16];
    if ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut sal).is_err() {
        return D.literal_texto(clave);
    }
    D.literal_texto(&verificador_scram(clave, &sal, 4096))
}

/// Verificador SCRAM-SHA-256 de PostgreSQL:
/// `SCRAM-SHA-256$<iteraciones>:<sal>$<StoredKey>:<ServerKey>` (RFC 5802 y
/// RFC 7677, en base64).
pub(crate) fn verificador_scram(clave: &str, sal: &[u8], iteraciones: u32) -> String {
    use base64::Engine;
    use ring::{digest, hmac, pbkdf2};
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut salada = [0u8; 32];
    let n = std::num::NonZeroU32::new(iteraciones.max(1)).expect("al menos una iteración");
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, n, sal, clave.as_bytes(), &mut salada);
    let llave = hmac::Key::new(hmac::HMAC_SHA256, &salada);
    let cliente = hmac::sign(&llave, b"Client Key");
    let guardada = digest::digest(&digest::SHA256, cliente.as_ref());
    let servidor = hmac::sign(&llave, b"Server Key");
    format!(
        "SCRAM-SHA-256${iteraciones}:{}${}:{}",
        b64.encode(sal),
        b64.encode(guardada.as_ref()),
        b64.encode(servidor.as_ref())
    )
}

pub(super) fn sql_cambio(c: &Cambio) -> Result<Vec<String>> {
    Ok(match c {
        Cambio::Crear { cuenta, clave } => {
            validar_nombre(D, &cuenta.nombre)?;
            no_fijo(cuenta, "crear")?;
            let mut s = format!("CREATE ROLE {} WITH", rol(&cuenta.nombre));
            for info in ATRIBUTOS {
                let (si, no) = palabra_atributo(info.atributo).unwrap_or_default();
                s.push(' ');
                s.push_str(if cuenta.tiene(info.atributo) { si } else { no });
            }
            if let Some(n) = cuenta.limite_conexiones {
                s.push_str(&format!(" CONNECTION LIMIT {}", limite(Some(n))?));
            }
            if let Some(h) = cuenta.caduca.as_deref().filter(|h| !h.trim().is_empty()) {
                s.push_str(&format!(" VALID UNTIL {}", hasta(Some(h))));
            }
            if let Some(k) = clave {
                s.push_str(&format!(" PASSWORD {}", clave_para_enviar(k)));
            }
            if !cuenta.miembro_de.is_empty() {
                let roles: Vec<String> = cuenta.miembro_de.iter().map(|r| rol(r)).collect();
                s.push_str(&format!(" IN ROLE {}", roles.join(", ")));
            }
            vec![s]
        }
        Cambio::Borrar(cuenta) => {
            no_fijo(cuenta, "borrar")?;
            vec![format!("DROP ROLE {}", rol(&cuenta.nombre))]
        }
        Cambio::Renombrar { cuenta, nuevo } => {
            no_fijo(cuenta, "renombrar")?;
            validar_nombre(D, nuevo)?;
            if nuevo.starts_with("pg_") {
                return Err(Error::Invalido("Los nombres que empiezan por pg_ están reservados".into()));
            }
            vec![format!("ALTER ROLE {} RENAME TO {}", rol(&cuenta.nombre), rol(nuevo))]
        }
        Cambio::CambiarClave { cuenta, clave } | Cambio::CambiarClaveSinPolitica { cuenta, clave } => {
            no_fijo(cuenta, "cambiar su contraseña")?;
            vec![format!("ALTER ROLE {} PASSWORD {}", rol(&cuenta.nombre), clave_para_enviar(clave))]
        }
        Cambio::Atributo { cuenta, atributo, activo } => {
            no_fijo(cuenta, "cambiar sus atributos")?;
            let Some((si, no)) = palabra_atributo(*atributo) else {
                return Err(no_soportado(&format!("el atributo {atributo:?}")));
            };
            vec![format!("ALTER ROLE {} {}", rol(&cuenta.nombre), if *activo { si } else { no })]
        }
        Cambio::LimiteConexiones { cuenta, limite: l } => {
            no_fijo(cuenta, "cambiar su límite de conexiones")?;
            vec![format!("ALTER ROLE {} CONNECTION LIMIT {}", rol(&cuenta.nombre), limite(*l)?)]
        }
        Cambio::Caducidad { cuenta, hasta: h } => {
            no_fijo(cuenta, "cambiar su caducidad")?;
            vec![format!("ALTER ROLE {} VALID UNTIL {}", rol(&cuenta.nombre), hasta(h.as_deref()))]
        }
        Cambio::Conceder { cuenta, permiso } => {
            if permiso.estado == EstadoPermiso::Denegado {
                return Err(no_soportado("denegar permisos (DENY)"));
            }
            let mut s = format!("GRANT {} ON {} TO {}", privilegio(permiso)?, objeto_grant(permiso)?, rol(&cuenta.nombre));
            if permiso.estado == EstadoPermiso::ConDelegacion {
                s.push_str(" WITH GRANT OPTION");
            }
            vec![s]
        }
        Cambio::Revocar { cuenta, permiso } => {
            vec![format!("REVOKE {} ON {} FROM {}", privilegio(permiso)?, objeto_grant(permiso)?, rol(&cuenta.nombre))]
        }
        Cambio::QuitarDelegacion { cuenta, permiso } => {
            vec![format!("REVOKE GRANT OPTION FOR {} ON {} FROM {}", privilegio(permiso)?, objeto_grant(permiso)?, rol(&cuenta.nombre))]
        }
        Cambio::AnadirARol { cuenta, rol: r } => vec![format!("GRANT {} TO {}", rol(r), rol(&cuenta.nombre))],
        Cambio::QuitarDeRol { cuenta, rol: r } => vec![quitar_de_rol(r, &cuenta.nombre)],
        Cambio::CambiarHost { .. } => return Err(no_soportado("el equipo de una cuenta (las cuentas no llevan host)")),
        Cambio::AnadirARolDeBase { .. } | Cambio::QuitarDeRolDeBase { .. } => {
            return Err(no_soportado("los roles de base (los roles son de todo el servidor)"));
        }
        Cambio::CrearUsuarioEnBase { .. } | Cambio::BorrarUsuarioEnBase { .. } => {
            return Err(no_soportado("el usuario en la base (los roles son de todo el servidor; el acceso a una base se da con CONNECT)"));
        }
    })
}

#[cfg(test)]
mod tests {
    /// Verificador de «pencil» con la sal «0123456789abcdef» y 4096
    /// iteraciones, calculado con hashlib de Python.
    const VERIFICADOR_PENCIL: &str =
        "SCRAM-SHA-256$4096:MDEyMzQ1Njc4OWFiY2RlZg==$nQpbZ77WudtqufPwikHXGRt6g2QJ4zns8bZLw273DRM=:jn2amWP1q1h+jgjy0YTO14S6/F02SV7taipOeB7ef20=";
    use super::*;

    fn cuenta(n: &str) -> Cuenta {
        Cuenta { nombre: n.into(), ..Default::default() }
    }

    fn conjunto(columnas: &[&str], filas: &[&[Option<&str>]]) -> Option<Conjunto> {
        Some(Conjunto {
            columnas: columnas.iter().map(|c| c.to_string()).collect(),
            filas: filas.iter().map(|f| f.iter().map(|x| x.map(str::to_string)).collect()).collect(),
        })
    }

    fn sql(c: Cambio) -> String {
        sql_cambio(&c).unwrap().join(";\n")
    }

    fn objeto(esquema: &str, nombre: &str, tipo: TipoObjetoPermiso) -> AmbitoPermiso {
        AmbitoPermiso::Objeto { base: None, esquema: Some(esquema.into()), nombre: nombre.into(), tipo }
    }

    fn permiso(p: &str, ambito: AmbitoPermiso, estado: EstadoPermiso) -> Permiso {
        Permiso { privilegio: p.into(), ambito, estado, columnas: vec![] }
    }

    #[test]
    fn lee_cuentas() {
        let roles = conjunto(
            &["nombre", "superusuario", "heredar", "crear_roles", "crear_bases", "entrar", "replicacion", "saltar_rls", "limite", "caduca"],
            &[
                &[Some("ana"), Some("f"), Some("t"), Some("f"), Some("t"), Some("t"), Some("f"), Some("f"), Some("5"), Some("2030-01-01 00:00:00+01")],
                &[Some("lectores"), Some("f"), Some("t"), Some("f"), Some("f"), Some("f"), Some("f"), Some("f"), Some("-1"), None],
                &[Some("pg_monitor"), Some("f"), Some("t"), Some("f"), Some("f"), Some("f"), Some("f"), Some("f"), Some("-1"), Some("infinity")],
            ],
        );
        let miembros = conjunto(&["miembro", "rol"], &[&[Some("ana"), Some("lectores")], &[Some("ana"), Some("lectores")]]);
        let v = cuentas_desde(&[roles, miembros]);
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].tipo, TipoCuenta::Usuario);
        assert!(v[0].tiene(Atributo::Entrar) && v[0].tiene(Atributo::CrearBases) && v[0].tiene(Atributo::Heredar) && !v[0].tiene(Atributo::Superusuario));
        assert_eq!(v[0].limite_conexiones, Some(5));
        assert_eq!(v[0].caduca.as_deref(), Some("2030-01-01 00:00:00+01"));
        assert_eq!(v[0].miembro_de, ["lectores"]);
        assert_eq!(v[1].tipo, TipoCuenta::Rol);
        assert_eq!(v[1].limite_conexiones, None);
        assert!(v[2].tipo == TipoCuenta::RolFijo && v[2].de_sistema && v[2].caduca.is_none());
        assert!(cuentas_desde(&[None, None]).is_empty());
    }

    #[test]
    fn lee_permisos() {
        let bases = conjunto(&["base", "privilegio", "delegable"], &[&[Some("tienda"), Some("CONNECT"), Some("f")]]);
        let esquemas = conjunto(&["esquema", "privilegio", "delegable"], &[&[Some("public"), Some("USAGE"), Some("t")]]);
        let rel = conjunto(
            &["esquema", "nombre", "clase", "privilegio", "delegable"],
            &[&[Some("public"), Some("t"), Some("r"), Some("SELECT"), Some("f")], &[Some("public"), Some("s"), Some("S"), Some("USAGE"), Some("f")]],
        );
        let rut = conjunto(&["esquema", "nombre", "privilegio", "delegable"], &[&[Some("public"), Some("f(integer)"), Some("EXECUTE"), Some("f")]]);
        let col = conjunto(
            &["esquema", "nombre", "clase", "columna", "privilegio", "delegable"],
            &[
                &[Some("public"), Some("v"), Some("v"), Some("a"), Some("SELECT"), Some("f")],
                &[Some("public"), Some("v"), Some("v"), Some("b"), Some("SELECT"), Some("f")],
            ],
        );
        let v = permisos_desde(&cuenta("ana"), &[bases, esquemas, rel, rut, col]);
        assert_eq!(v.len(), 6);
        assert_eq!(v[0], permiso("CONNECT", AmbitoPermiso::Base("tienda".into()), EstadoPermiso::Concedido));
        assert_eq!(v[1].estado, EstadoPermiso::ConDelegacion);
        assert!(matches!(&v[3].ambito, AmbitoPermiso::Objeto { tipo: TipoObjetoPermiso::Secuencia, .. }));
        assert!(matches!(&v[4].ambito, AmbitoPermiso::Objeto { tipo: TipoObjetoPermiso::Rutina, nombre, .. } if nombre == "f(integer)"));
        assert_eq!(v[5].columnas, ["a", "b"]);
        assert!(matches!(&v[5].ambito, AmbitoPermiso::Objeto { tipo: TipoObjetoPermiso::Vista, .. }));
    }

    #[test]
    fn consultas_citan_el_nombre() {
        let q = consultas_permisos(&cuenta("o'brien"));
        assert_eq!(q.len(), 5);
        assert!(q.iter().all(|c| c.sql.contains("rolname = 'o''brien'")));
    }

    #[test]
    fn crear_y_atributos() {
        let mut c = cuenta("Ana");
        c.atributos = vec![Atributo::Entrar, Atributo::Heredar];
        c.limite_conexiones = Some(3);
        c.caduca = Some("2030-01-01".into());
        let creado = sql(Cambio::Crear { cuenta: c.clone(), clave: Some("o'k".into()) });
        assert!(
            creado.starts_with(
                "CREATE ROLE \"Ana\" WITH LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE INHERIT NOREPLICATION NOBYPASSRLS \
                 CONNECTION LIMIT 3 VALID UNTIL '2030-01-01' PASSWORD 'SCRAM-SHA-256$4096:"
            ) && !creado.contains("o''k"),
            "{creado}"
        );
        assert_eq!(sql(Cambio::Borrar(c.clone())), "DROP ROLE \"Ana\"");
        assert_eq!(sql(Cambio::Renombrar { cuenta: c.clone(), nuevo: "ana".into() }), "ALTER ROLE \"Ana\" RENAME TO \"ana\"");
        let s = sql(Cambio::CambiarClave { cuenta: c.clone(), clave: "x".into() });
        assert!(s.starts_with("ALTER ROLE \"Ana\" PASSWORD 'SCRAM-SHA-256$4096:") && !s.contains("'x'"), "{s}");
        // No ASCII: en texto (el servidor aplica SASLprep).
        assert_eq!(sql(Cambio::CambiarClave { cuenta: c.clone(), clave: "ñ".into() }), "ALTER ROLE \"Ana\" PASSWORD 'ñ'");
        // Vector calculado aparte con hashlib de Python.
        assert_eq!(verificador_scram("pencil", b"0123456789abcdef", 4096), VERIFICADOR_PENCIL);
        assert_eq!(sql(Cambio::Atributo { cuenta: c.clone(), atributo: Atributo::SaltarSeguridadFilas, activo: true }), "ALTER ROLE \"Ana\" BYPASSRLS");
        assert_eq!(sql(Cambio::Atributo { cuenta: c.clone(), atributo: Atributo::Superusuario, activo: false }), "ALTER ROLE \"Ana\" NOSUPERUSER");
        assert_eq!(sql(Cambio::LimiteConexiones { cuenta: c.clone(), limite: None }), "ALTER ROLE \"Ana\" CONNECTION LIMIT -1");
        assert_eq!(sql(Cambio::Caducidad { cuenta: c.clone(), hasta: None }), "ALTER ROLE \"Ana\" VALID UNTIL 'infinity'");
        assert_eq!(sql(Cambio::AnadirARol { cuenta: c.clone(), rol: "lectores".into() }), "GRANT \"lectores\" TO \"Ana\"");
        let q = sql(Cambio::QuitarDeRol { cuenta: c.clone(), rol: "lectores".into() });
        assert!(q.starts_with("DO $dbc$") && q.ends_with("$dbc$") && q.contains("GRANTED BY %I', 'lectores', 'Ana', g)"), "{q}");
        assert!(quitar_de_rol("a$dbc$b", "x").starts_with("DO $dbcx$"));
        // El divisor de sentencias no parte el bloque por sus `;`.
        let script = sql_cambios(D, &[Cambio::QuitarDeRol { cuenta: c.clone(), rol: "lectores".into() }, Cambio::Borrar(c.clone())]).unwrap();
        let partes = crate::lexico::dividir_sentencias(D, &script);
        assert_eq!(partes.len(), 2, "{partes:?}");
        assert!(partes[0].texto.starts_with("DO $dbc$") && partes[0].texto.ends_with("$dbc$"));
    }

    #[test]
    fn permisos_en_sql() {
        let c = cuenta("ana");
        let base = permiso("CONNECT", AmbitoPermiso::Base("tienda".into()), EstadoPermiso::ConDelegacion);
        assert_eq!(sql(Cambio::Conceder { cuenta: c.clone(), permiso: base.clone() }), "GRANT CONNECT ON DATABASE \"tienda\" TO \"ana\" WITH GRANT OPTION");
        assert_eq!(sql(Cambio::QuitarDelegacion { cuenta: c.clone(), permiso: base }), "REVOKE GRANT OPTION FOR CONNECT ON DATABASE \"tienda\" FROM \"ana\"");
        let esq = permiso("USAGE", AmbitoPermiso::Esquema { base: None, esquema: "ventas".into() }, EstadoPermiso::Concedido);
        assert_eq!(sql(Cambio::Revocar { cuenta: c.clone(), permiso: esq }), "REVOKE USAGE ON SCHEMA \"ventas\" FROM \"ana\"");
        let todas = permiso("SELECT", AmbitoPermiso::TodasLasTablas { esquema: "ventas".into() }, EstadoPermiso::Concedido);
        assert_eq!(sql(Cambio::Conceder { cuenta: c.clone(), permiso: todas }), "GRANT SELECT ON ALL TABLES IN SCHEMA \"ventas\" TO \"ana\"");
        let mut col = permiso("select", objeto("public", "Pedidos", TipoObjetoPermiso::Tabla), EstadoPermiso::Concedido);
        col.columnas = vec!["id".into(), "Total".into()];
        assert_eq!(sql(Cambio::Conceder { cuenta: c.clone(), permiso: col }), "GRANT SELECT (\"id\", \"Total\") ON TABLE \"public\".\"Pedidos\" TO \"ana\"");
        let sec = permiso("USAGE", objeto("public", "s", TipoObjetoPermiso::Secuencia), EstadoPermiso::Concedido);
        assert_eq!(sql(Cambio::Conceder { cuenta: c.clone(), permiso: sec }), "GRANT USAGE ON SEQUENCE \"public\".\"s\" TO \"ana\"");
        let rut = permiso("EXECUTE", objeto("public", "calcular(integer, text)", TipoObjetoPermiso::Rutina), EstadoPermiso::Concedido);
        assert_eq!(sql(Cambio::Revocar { cuenta: c.clone(), permiso: rut }), "REVOKE EXECUTE ON ROUTINE \"public\".calcular(integer, text) FROM \"ana\"");
    }

    #[test]
    fn errores() {
        let c = cuenta("ana");
        let fijo = Cuenta { nombre: "pg_monitor".into(), tipo: TipoCuenta::RolFijo, ..Default::default() };
        assert!(sql_cambio(&Cambio::Borrar(fijo)).is_err());
        assert!(sql_cambio(&Cambio::CambiarHost { cuenta: c.clone(), nuevo: "%".into() }).is_err());
        assert!(sql_cambio(&Cambio::Atributo { cuenta: c.clone(), atributo: Atributo::Bloqueada, activo: true }).is_err());
        assert!(sql_cambio(&Cambio::CrearUsuarioEnBase { cuenta: c.clone(), usuario: "x".into() }).is_err());
        assert!(sql_cambio(&Cambio::LimiteConexiones { cuenta: c.clone(), limite: Some(-5) }).is_err());
        assert!(sql_cambio(&Cambio::Renombrar { cuenta: c.clone(), nuevo: "pg_x".into() }).is_err());
        let denegar = permiso("SELECT", AmbitoPermiso::Base("b".into()), EstadoPermiso::Denegado);
        assert!(sql_cambio(&Cambio::Conceder { cuenta: c.clone(), permiso: denegar }).is_err());
        let servidor = permiso("SELECT", AmbitoPermiso::Servidor, EstadoPermiso::Concedido);
        assert!(sql_cambio(&Cambio::Conceder { cuenta: c.clone(), permiso: servidor }).is_err());
        let raro = permiso("SELECT; DROP", AmbitoPermiso::Base("b".into()), EstadoPermiso::Concedido);
        assert!(sql_cambio(&Cambio::Conceder { cuenta: c.clone(), permiso: raro }).is_err());
        let mut col = permiso("SELECT", AmbitoPermiso::Base("b".into()), EstadoPermiso::Concedido);
        col.columnas = vec!["a".into()];
        assert!(sql_cambio(&Cambio::Conceder { cuenta: c, permiso: col }).is_err());
        assert!(privilegios(&AmbitoPermiso::Servidor).is_empty());
        assert_eq!(atributos().len(), 7);
    }
}
