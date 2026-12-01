//! Traducción de los errores del servidor a mensajes comprensibles.
//!
//! Cada motor da un código (SQLSTATE en PostgreSQL, número en MySQL,
//! MariaDB y SQL Server, código extendido en SQLite) y un texto en inglés.
//! Aquí se reconocen los más habituales y se explica qué pasa y qué hacer.
//! Lo que no se reconoce se devuelve tal cual, con una explicación genérica.

use serde::{Deserialize, Serialize};

use crate::{Catalogo, Dialecto};

/// Categoría del error (decide el icono y si se ofrece reconectar).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CategoriaError {
    Sintaxis,
    ObjetoInexistente,
    ObjetoDuplicado,
    /// Clave única, clave foránea, NOT NULL o CHECK.
    Restriccion,
    TipoDeDatos,
    Permisos,
    Conexion,
    Autenticacion,
    /// Interbloqueo o espera de bloqueo agotada: se puede reintentar.
    Bloqueo,
    TiempoAgotado,
    Cancelado,
    Recursos,
    Otro,
}

/// Error del servidor tal como lo entrega el motor.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ErrorServidor {
    /// SQLSTATE de cinco caracteres, si el motor lo da.
    pub sqlstate: Option<String>,
    /// Código numérico propio del motor (1064 en MySQL, 208 en SQL Server…).
    pub codigo: Option<i64>,
    pub mensaje: String,
    /// Posición (carácter, desde 1) que indica el servidor, si la indica.
    pub posicion: Option<u32>,
    /// Detalle y pista adicionales (PostgreSQL).
    pub detalle: Option<String>,
    pub pista: Option<String>,
}

/// Error explicado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorTraducido {
    pub categoria: CategoriaError,
    /// Frase corta: «La tabla "pedido" no existe».
    pub titulo: String,
    /// Qué significa.
    pub explicacion: String,
    /// Qué hacer: «¿Quería decir "pedidos"?».
    pub sugerencia: Option<String>,
    /// Si se puede reintentar sin cambiar nada (bloqueos, conexión).
    pub reintentable: bool,
    /// El error original, siempre visible en «Detalles».
    pub original: ErrorServidor,
}

/// Traduce un error. Con catálogo, sugiere nombres parecidos (distancia de
/// edición) para tablas y columnas inexistentes.
pub fn traducir(dialecto: Dialecto, error: &ErrorServidor, catalogo: Option<&Catalogo>) -> ErrorTraducido {
    let tipo = reconocer(dialecto, error);
    let m = error.mensaje.as_str();
    let nombre = extraer_nombre(dialecto, tipo, m, error.detalle.as_deref());
    let mut sugerencia = None;
    let (titulo, explicacion, categoria, reintentable) = match tipo {
        Tipo::Sintaxis => {
            let cerca = cerca_de(m);
            let titulo = match &cerca {
                Some(c) if !c.is_empty() => format!("Error de sintaxis cerca de «{c}»"),
                _ => "Error de sintaxis".to_string(),
            };
            let donde = error.posicion.map(|p| format!(" (carácter {p})")).unwrap_or_default();
            sugerencia = Some(
                "Revise comas, paréntesis y comillas justo antes de ese punto; un nombre que sea palabra reservada \
                 hay que escribirlo entre comillas."
                    .to_string(),
            );
            (titulo, format!("El servidor no entiende la sentencia{donde}."), CategoriaError::Sintaxis, false)
        }
        Tipo::TablaInexistente => {
            let n = nombre.clone().unwrap_or_default();
            if let (Some(cat), false) = (catalogo, n.is_empty()) {
                let base = n.rsplit('.').next().unwrap_or(&n).to_string();
                let nombres: Vec<&str> = cat.tablas.iter().map(|t| t.tabla.nombre.as_str()).collect();
                sugerencia = parecidos(&base, &nombres).first().map(|p| format!("¿Quería decir «{p}»?"));
            }
            sugerencia.get_or_insert_with(|| match dialecto {
                Dialecto::SqlServer => "Compruebe el nombre y el esquema. Si la tabla es de otra base, escriba la base delante \
                    (base.esquema.tabla) o elija esa base en la barra de la pestaña; si es nueva, refresque el catálogo."
                    .into(),
                Dialecto::MySql | Dialecto::MariaDb => "Compruebe el nombre. Si la tabla es de otra base, escriba la base delante \
                    (base.tabla) o elija esa base en la barra de la pestaña; si es nueva, refresque el catálogo."
                    .into(),
                _ => "Compruebe el nombre y el esquema, o refresque el catálogo si la tabla es nueva.".into(),
            });
            (
                if n.is_empty() { "La tabla no existe".into() } else { format!("La tabla «{n}» no existe") },
                "La sentencia usa una tabla o vista que no está en la base de datos (o no se ve desde el esquema actual).".into(),
                CategoriaError::ObjetoInexistente,
                false,
            )
        }
        Tipo::ColumnaInexistente => {
            let n = nombre.clone().unwrap_or_default();
            if let (Some(cat), false) = (catalogo, n.is_empty()) {
                let base = n.rsplit('.').next().unwrap_or(&n).to_string();
                let mut nombres: Vec<&str> = cat.tablas.iter().flat_map(|t| t.columnas.iter().map(|c| c.nombre.as_str())).collect();
                nombres.sort_unstable();
                nombres.dedup();
                sugerencia = parecidos(&base, &nombres).first().map(|p| format!("¿Quería decir «{p}»?"));
            }
            if sugerencia.is_none() && dialecto == Dialecto::Postgres && n.chars().any(|c| c.is_ascii_uppercase()) {
                sugerencia = Some("En PostgreSQL los nombres con mayúsculas hay que escribirlos entre comillas dobles.".into());
            }
            if sugerencia.is_none() && matches!(dialecto, Dialecto::Postgres | Dialecto::Sqlite) && m.contains('"') {
                sugerencia = Some("Las comillas dobles son para nombres; los textos van entre comillas simples ('…').".into());
            }
            (
                if n.is_empty() { "La columna no existe".into() } else { format!("La columna «{n}» no existe") },
                "La sentencia usa una columna que no tiene ninguna de las tablas de la consulta.".into(),
                CategoriaError::ObjetoInexistente,
                false,
            )
        }
        Tipo::FuncionInexistente => (
            match &nombre {
                Some(n) => format!("La función «{n}» no existe"),
                None => "La función no existe".into(),
            },
            "No hay ninguna función con ese nombre y esos tipos de argumentos.".into(),
            CategoriaError::ObjetoInexistente,
            false,
        ),
        Tipo::BaseInexistente => (
            match &nombre {
                Some(n) => format!("La base de datos o el esquema «{n}» no existe"),
                None => "La base de datos o el esquema no existe".into(),
            },
            "El nombre de la base de datos o del esquema no es correcto, o no tiene acceso a él.".into(),
            CategoriaError::ObjetoInexistente,
            false,
        ),
        Tipo::Duplicado => {
            let detalle = valor_duplicado(error);
            let que = detalle.map(|d| format!(" ({d})")).unwrap_or_default();
            sugerencia = Some("Use otro valor o actualice la fila que ya existe en lugar de insertar otra.".into());
            (
                format!("Valor repetido{que}"),
                match &nombre {
                    Some(n) => format!("Ya hay una fila con ese valor y la restricción «{n}» no permite repetirlo."),
                    None => "Ya hay una fila con ese valor y la clave o la restricción UNIQUE no permite repetirlo.".into(),
                },
                CategoriaError::Restriccion,
                false,
            )
        }
        Tipo::ForaneaHija => {
            sugerencia = Some("Cree antes la fila a la que apunta o corrija el valor de la clave foránea.".into());
            (
                "La fila apunta a otra que no existe".into(),
                format!(
                    "La clave foránea{} exige que el valor exista en la tabla relacionada.",
                    nombre.as_ref().map(|n| format!(" «{n}»")).unwrap_or_default()
                ),
                CategoriaError::Restriccion,
                false,
            )
        }
        Tipo::ForaneaMadre => {
            sugerencia = Some("Borre o cambie antes las filas que dependen de ella, o use ON DELETE CASCADE.".into());
            (
                "Hay filas que dependen de esta".into(),
                format!(
                    "No se puede borrar ni cambiar la clave porque otras filas la usan{}.",
                    nombre.as_ref().map(|n| format!(" (clave foránea «{n}»)")).unwrap_or_default()
                ),
                CategoriaError::Restriccion,
                false,
            )
        }
        Tipo::Foranea => {
            sugerencia = Some("Compruebe que el valor existe en la tabla relacionada y que no hay filas que dependan de esta.".into());
            ("No se cumple una clave foránea".into(), "La fila no casa con la tabla relacionada.".into(), CategoriaError::Restriccion, false)
        }
        Tipo::NoNulo => {
            let n = nombre.clone().unwrap_or_default();
            sugerencia = Some("Dé un valor a esa columna o defina un valor por defecto.".into());
            (
                if n.is_empty() { "Falta un valor obligatorio".into() } else { format!("Falta el valor de «{n}»") },
                "La columna no admite NULL y la sentencia no le da valor.".into(),
                CategoriaError::Restriccion,
                false,
            )
        }
        Tipo::Comprobacion => (
            "No se cumple una comprobación (CHECK)".into(),
            format!(
                "Algún valor no cumple la regla{} de la tabla.",
                nombre.as_ref().map(|n| format!(" «{n}»")).unwrap_or_default()
            ),
            CategoriaError::Restriccion,
            false,
        ),
        Tipo::Tipo => {
            sugerencia = Some("Revise el valor: números sin comillas ni separador de miles, fechas como AAAA-MM-DD.".into());
            (
                "El valor no es del tipo de la columna".into(),
                format!("No se puede convertir el valor{}.", nombre.as_ref().map(|n| format!(" «{n}»")).unwrap_or_default()),
                CategoriaError::TipoDeDatos,
                false,
            )
        }
        Tipo::Largo => (
            "El valor es demasiado largo".into(),
            "El texto o el número no cabe en la columna.".into(),
            CategoriaError::TipoDeDatos,
            false,
        ),
        Tipo::DivisionCero => ("División por cero".into(), "Alguna expresión divide entre cero.".into(), CategoriaError::TipoDeDatos, false),
        Tipo::ObjetoDuplicado => (
            match &nombre {
                Some(n) => format!("«{n}» ya existe"),
                None => "El objeto ya existe".into(),
            },
            "Ya hay una tabla, columna u otro objeto con ese nombre.".into(),
            CategoriaError::ObjetoDuplicado,
            false,
        ),
        Tipo::Permisos => {
            sugerencia = Some("Pida al administrador el permiso necesario o use otro usuario.".into());
            ("Sin permiso".into(), "El usuario de la conexión no tiene permiso para hacer esto.".into(), CategoriaError::Permisos, false)
        }
        Tipo::SoloLectura => (
            "La base de datos es de solo lectura".into(),
            "No se puede escribir: el archivo o la base de datos están abiertos solo para leer.".into(),
            CategoriaError::Permisos,
            false,
        ),
        Tipo::Autenticacion => {
            sugerencia = Some("Compruebe el usuario y la contraseña de la conexión.".into());
            ("Usuario o contraseña incorrectos".into(), "El servidor ha rechazado las credenciales.".into(), CategoriaError::Autenticacion, false)
        }
        Tipo::Interbloqueo => {
            sugerencia = Some("Vuelva a ejecutar la transacción.".into());
            (
                "Interbloqueo".into(),
                "Dos transacciones se esperaban mutuamente y el servidor ha cancelado esta.".into(),
                CategoriaError::Bloqueo,
                true,
            )
        }
        Tipo::Bloqueo => {
            sugerencia = Some("Espere a que termine la otra transacción y vuelva a intentarlo.".into());
            ("Datos bloqueados".into(), "Otra conexión tiene bloqueadas las filas o la tabla.".into(), CategoriaError::Bloqueo, true)
        }
        Tipo::Serializacion => {
            sugerencia = Some("Vuelva a ejecutar la transacción.".into());
            (
                "Conflicto entre transacciones".into(),
                "Otra transacción ha cambiado los mismos datos a la vez.".into(),
                CategoriaError::Bloqueo,
                true,
            )
        }
        Tipo::Tiempo => {
            sugerencia = Some("Limite las filas, añada un índice o aumente el tiempo máximo de la conexión.".into());
            ("Tiempo agotado".into(), "La consulta ha tardado más de lo permitido.".into(), CategoriaError::TiempoAgotado, true)
        }
        Tipo::Cancelado => ("Consulta cancelada".into(), "La ejecución se ha cancelado.".into(), CategoriaError::Cancelado, false),
        Tipo::Conexion => {
            sugerencia = Some("Compruebe que el servidor está en marcha y la red; después vuelva a conectar.".into());
            ("Se ha perdido la conexión".into(), "No se puede hablar con el servidor.".into(), CategoriaError::Conexion, true)
        }
        Tipo::TransaccionAbortada => {
            sugerencia = Some("Ejecute ROLLBACK para deshacer la transacción y empiece de nuevo.".into());
            (
                "La transacción está abortada".into(),
                "Una sentencia anterior falló y el servidor ignora las siguientes hasta terminar la transacción.".into(),
                CategoriaError::Otro,
                false,
            )
        }
        Tipo::Recursos => (
            "Sin recursos en el servidor".into(),
            "Falta memoria, disco o conexiones libres en el servidor.".into(),
            CategoriaError::Recursos,
            true,
        ),
        Tipo::Desconocido => (
            "Error del servidor".into(),
            "El servidor ha devuelto un error que DBcontroler no sabe explicar; el mensaje original está en los detalles.".into(),
            CategoriaError::Otro,
            false,
        ),
    };
    if sugerencia.is_none()
        && let Some(p) = &error.pista
    {
        sugerencia = Some(p.clone());
    }
    ErrorTraducido { categoria, titulo, explicacion, sugerencia, reintentable, original: error.clone() }
}

/// Tipo de error reconocido.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tipo {
    Sintaxis,
    TablaInexistente,
    ColumnaInexistente,
    FuncionInexistente,
    BaseInexistente,
    Duplicado,
    ForaneaHija,
    ForaneaMadre,
    Foranea,
    NoNulo,
    Comprobacion,
    Tipo,
    Largo,
    DivisionCero,
    ObjetoDuplicado,
    Permisos,
    SoloLectura,
    Autenticacion,
    Interbloqueo,
    Bloqueo,
    Serializacion,
    Tiempo,
    Cancelado,
    Conexion,
    TransaccionAbortada,
    Recursos,
    Desconocido,
}

fn reconocer(d: Dialecto, e: &ErrorServidor) -> Tipo {
    let m = e.mensaje.to_lowercase();
    // Códigos propios del motor.
    if let Some(c) = e.codigo {
        let t = match d {
            Dialecto::MySql | Dialecto::MariaDb => match c {
                1064 | 1149 => Some(Tipo::Sintaxis),
                1146 | 1051 => Some(Tipo::TablaInexistente),
                1054 => Some(Tipo::ColumnaInexistente),
                1305 => Some(Tipo::FuncionInexistente),
                1049 => Some(Tipo::BaseInexistente),
                1062 | 1586 => Some(Tipo::Duplicado),
                1452 | 1216 => Some(Tipo::ForaneaHija),
                1451 | 1217 => Some(Tipo::ForaneaMadre),
                1048 | 1364 => Some(Tipo::NoNulo),
                3819 | 4025 => Some(Tipo::Comprobacion),
                1366 | 1292 | 1265 => Some(Tipo::Tipo),
                1406 | 1264 => Some(Tipo::Largo),
                1365 => Some(Tipo::DivisionCero),
                1050 | 1060 | 1061 => Some(Tipo::ObjetoDuplicado),
                1142 | 1143 | 1044 | 1227 | 1370 => Some(Tipo::Permisos),
                1045 | 1698 => Some(Tipo::Autenticacion),
                1213 => Some(Tipo::Interbloqueo),
                1205 => Some(Tipo::Bloqueo),
                3024 | 1969 => Some(Tipo::Tiempo),
                1317 => Some(Tipo::Cancelado),
                2002 | 2003 | 2006 | 2013 | 2055 => Some(Tipo::Conexion),
                1040 | 1041 | 1114 | 1021 => Some(Tipo::Recursos),
                1290 | 1836 => Some(Tipo::SoloLectura),
                _ => None,
            },
            Dialecto::SqlServer => match c {
                102 | 156 | 170 | 105 | 319 => Some(Tipo::Sintaxis),
                208 => Some(Tipo::TablaInexistente),
                207 => Some(Tipo::ColumnaInexistente),
                195 | 4121 => Some(Tipo::FuncionInexistente),
                911 | 4060 => Some(Tipo::BaseInexistente),
                2627 | 2601 => Some(Tipo::Duplicado),
                547 if m.contains("check constraint") => Some(Tipo::Comprobacion),
                547 if m.contains("delete") || m.contains("reference constraint") => Some(Tipo::ForaneaMadre),
                547 => Some(Tipo::ForaneaHija),
                515 => Some(Tipo::NoNulo),
                245 | 8114 | 241 | 242 | 8115 => Some(Tipo::Tipo),
                8152 | 2628 => Some(Tipo::Largo),
                8134 => Some(Tipo::DivisionCero),
                2714 | 2705 | 1913 => Some(Tipo::ObjetoDuplicado),
                229 | 230 | 262 | 297 | 300 => Some(Tipo::Permisos),
                18456 => Some(Tipo::Autenticacion),
                1205 => Some(Tipo::Interbloqueo),
                1222 => Some(Tipo::Bloqueo),
                3960 => Some(Tipo::Serializacion),
                701 | 1105 | 9002 => Some(Tipo::Recursos),
                3906 => Some(Tipo::SoloLectura),
                _ => None,
            },
            Dialecto::Sqlite => match c & 0xff {
                5 | 6 => Some(Tipo::Bloqueo),
                9 => Some(Tipo::Cancelado),
                8 => Some(Tipo::SoloLectura),
                13 => Some(Tipo::Recursos),
                19 => match c {
                    2067 | 1555 => Some(Tipo::Duplicado),
                    787 => Some(Tipo::Foranea),
                    1299 => Some(Tipo::NoNulo),
                    275 => Some(Tipo::Comprobacion),
                    _ => None,
                },
                20 => Some(Tipo::Tipo),
                23 => Some(Tipo::Permisos),
                _ => None,
            },
            Dialecto::Postgres => None,
        };
        if let Some(t) = t {
            return t;
        }
    }
    // SQLSTATE.
    if let Some(s) = e.sqlstate.as_deref() {
        let t = match s {
            "42601" | "42000" | "42S00" => Some(Tipo::Sintaxis),
            "42P01" | "42S02" => Some(Tipo::TablaInexistente),
            "42703" | "42S22" => Some(Tipo::ColumnaInexistente),
            "42883" => Some(Tipo::FuncionInexistente),
            "3D000" | "3F000" => Some(Tipo::BaseInexistente),
            "23505" => Some(Tipo::Duplicado),
            "23503" if m.contains("still referenced") || m.contains("update or delete") => Some(Tipo::ForaneaMadre),
            "23503" => Some(Tipo::ForaneaHija),
            "23502" => Some(Tipo::NoNulo),
            "23514" => Some(Tipo::Comprobacion),
            "22P02" | "22007" | "22008" | "42804" | "22018" | "42846" => Some(Tipo::Tipo),
            "22001" | "22003" => Some(Tipo::Largo),
            "22012" => Some(Tipo::DivisionCero),
            "42P07" | "42701" | "42710" | "42P06" | "42723" => Some(Tipo::ObjetoDuplicado),
            "42501" => Some(Tipo::Permisos),
            "28P01" | "28000" => Some(Tipo::Autenticacion),
            "40P01" => Some(Tipo::Interbloqueo),
            "55P03" => Some(Tipo::Bloqueo),
            "40001" => Some(Tipo::Serializacion),
            "57014" if m.contains("timeout") => Some(Tipo::Tiempo),
            "57014" => Some(Tipo::Cancelado),
            "25P02" => Some(Tipo::TransaccionAbortada),
            "25006" => Some(Tipo::SoloLectura),
            "23000" if m.contains("duplicate") => Some(Tipo::Duplicado),
            _ if s.starts_with("08") => Some(Tipo::Conexion),
            _ if s.starts_with("53") => Some(Tipo::Recursos),
            _ if s.starts_with("28") => Some(Tipo::Autenticacion),
            _ if s.starts_with("22") => Some(Tipo::Tipo),
            _ => None,
        };
        if let Some(t) = t {
            return t;
        }
    }
    // Mensajes (sobre todo SQLite).
    let reglas: &[(&str, Tipo)] = &[
        ("no such table", Tipo::TablaInexistente),
        ("no such column", Tipo::ColumnaInexistente),
        ("no such function", Tipo::FuncionInexistente),
        ("unique constraint failed", Tipo::Duplicado),
        ("foreign key constraint failed", Tipo::Foranea),
        ("not null constraint failed", Tipo::NoNulo),
        ("check constraint failed", Tipo::Comprobacion),
        ("database is locked", Tipo::Bloqueo),
        ("database table is locked", Tipo::Bloqueo),
        ("syntax error", Tipo::Sintaxis),
        ("incomplete input", Tipo::Sintaxis),
        ("unrecognized token", Tipo::Sintaxis),
        ("already exists", Tipo::ObjetoDuplicado),
        ("duplicate column name", Tipo::ObjetoDuplicado),
        ("datatype mismatch", Tipo::Tipo),
        ("readonly database", Tipo::SoloLectura),
        ("read-only", Tipo::SoloLectura),
        ("interrupted", Tipo::Cancelado),
        ("database or disk is full", Tipo::Recursos),
        ("out of memory", Tipo::Recursos),
        ("deadlock", Tipo::Interbloqueo),
        ("lock wait timeout", Tipo::Bloqueo),
        ("timeout", Tipo::Tiempo),
        ("timed out", Tipo::Tiempo),
        ("connection refused", Tipo::Conexion),
        ("connection reset", Tipo::Conexion),
        ("broken pipe", Tipo::Conexion),
        ("server has gone away", Tipo::Conexion),
        ("lost connection", Tipo::Conexion),
        ("permission denied", Tipo::Permisos),
        ("access denied", Tipo::Permisos),
        ("password authentication failed", Tipo::Autenticacion),
        ("login failed", Tipo::Autenticacion),
        ("division by zero", Tipo::DivisionCero),
        ("divide by zero", Tipo::DivisionCero),
    ];
    for (p, t) in reglas {
        if m.contains(p) {
            return *t;
        }
    }
    Tipo::Desconocido
}

/// Primer texto entre comillas (simples, dobles o acentos graves) tras la
/// posición `desde` del mensaje.
fn entre_comillas(m: &str) -> Option<String> {
    for (a, c) in [('"', '"'), ('\'', '\''), ('`', '`'), ('«', '»')] {
        if let Some(i) = m.find(a) {
            let resto = &m[i + a.len_utf8()..];
            if let Some(j) = resto.find(c) {
                return Some(resto[..j].to_string());
            }
        }
    }
    None
}

/// Nombre del objeto del error, según el formato de cada motor.
fn extraer_nombre(d: Dialecto, t: Tipo, m: &str, detalle: Option<&str>) -> Option<String> {
    let tras = |marca: &str| -> Option<String> {
        let i = m.to_lowercase().find(marca)?;
        let resto = m[i + marca.len()..].trim();
        let fin = resto.find(|c: char| c.is_whitespace() || c == ',' || c == ';').unwrap_or(resto.len());
        let x = resto[..fin].trim_matches(|c| c == '"' || c == '\'' || c == '`' || c == '.');
        if x.is_empty() { None } else { Some(x.to_string()) }
    };
    match t {
        Tipo::TablaInexistente => {
            if d == Dialecto::Sqlite || m.contains("no such table") {
                return tras("no such table:");
            }
            let n = entre_comillas(m)?;
            // MySQL: 'base.tabla'
            Some(if matches!(d, Dialecto::MySql | Dialecto::MariaDb) { n.rsplit('.').next().unwrap_or(&n).to_string() } else { n })
        }
        Tipo::ColumnaInexistente => {
            if m.contains("no such column") {
                return tras("no such column:");
            }
            // PostgreSQL: column "x" does not exist / column t.x does not exist
            if let Some(n) = entre_comillas(m) {
                return Some(n);
            }
            tras("column ")
        }
        Tipo::NoNulo => {
            if m.contains("NOT NULL constraint failed") {
                return tras("constraint failed:").map(|x| x.rsplit('.').next().unwrap_or(&x).to_string());
            }
            entre_comillas(m)
        }
        Tipo::Duplicado | Tipo::ForaneaHija | Tipo::ForaneaMadre | Tipo::Comprobacion => {
            if m.contains("constraint failed:") {
                return tras("constraint failed:");
            }
            // PostgreSQL: … constraint "nombre"; MySQL: … for key 'nombre'
            if let Some(i) = m.find("constraint") {
                if let Some(n) = entre_comillas(&m[i..]) {
                    return Some(n);
                }
            }
            if let Some(i) = m.find("for key") {
                return entre_comillas(&m[i..]);
            }
            let _ = detalle;
            None
        }
        Tipo::Tipo => entre_comillas(m),
        Tipo::FuncionInexistente | Tipo::BaseInexistente | Tipo::ObjetoDuplicado => {
            if m.contains("no such function") {
                return tras("no such function:");
            }
            entre_comillas(m).or_else(|| tras("function "))
        }
        _ => None,
    }
}

/// Lo que dice el servidor sobre el valor repetido.
fn valor_duplicado(e: &ErrorServidor) -> Option<String> {
    // PostgreSQL: DETAIL «Key (email)=(a@b.es) already exists.»
    if let Some(d) = &e.detalle
        && let Some(i) = d.find("Key (")
    {
        let resto = &d[i + 5..];
        let cols = resto.split(")=(").next()?;
        let valor = resto.split(")=(").nth(1)?.split(')').next()?;
        return Some(format!("{cols} = {valor}"));
    }
    let m = &e.mensaje;
    // MySQL: Duplicate entry 'x' for key 'k'
    if let Some(i) = m.find("Duplicate entry") {
        return entre_comillas(&m[i..]).map(|v| format!("«{v}»"));
    }
    // SQL Server: The duplicate key value is (x).
    if let Some(i) = m.find("duplicate key value is (") {
        let resto = &m[i + 24..];
        return resto.split(")").next().map(|v| format!("«{v}»"));
    }
    // SQLite: UNIQUE constraint failed: t.col
    if let Some(i) = m.find("UNIQUE constraint failed:") {
        return Some(m[i + 25..].trim().to_string());
    }
    None
}

/// Lo que va tras «near» (MySQL, SQLite) o «Incorrect syntax near» (SQL
/// Server) o «at or near» (PostgreSQL).
fn cerca_de(m: &str) -> Option<String> {
    let i = m.find("near")?;
    let resto = &m[i + 4..];
    if let Some(n) = entre_comillas(resto) {
        return Some(n.chars().take(40).collect());
    }
    None
}

/// Nombres del catálogo más parecidos a `nombre` (como mucho 3).
pub fn parecidos(nombre: &str, candidatos: &[&str]) -> Vec<String> {
    let mut v: Vec<(usize, &str)> = candidatos
        .iter()
        .map(|c| (distancia(&nombre.to_lowercase(), &c.to_lowercase()), *c))
        .filter(|(d, c)| *d <= (c.chars().count() / 3).max(2))
        .collect();
    v.sort();
    v.into_iter().take(3).map(|(_, c)| c.to_string()).collect()
}

/// Distancia de Levenshtein en caracteres.
fn distancia(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut fila: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut anterior = fila[0];
        fila[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let actual = fila[j + 1];
            fila[j + 1] = if ca == *cb { anterior } else { 1 + anterior.min(fila[j]).min(fila[j + 1]) };
            anterior = actual;
        }
    }
    fila[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::catalogo::ejemplo;

    fn e(sqlstate: Option<&str>, codigo: Option<i64>, mensaje: &str) -> ErrorServidor {
        ErrorServidor { sqlstate: sqlstate.map(str::to_string), codigo, mensaje: mensaje.into(), ..Default::default() }
    }

    #[test]
    fn tablas_y_columnas_inexistentes() {
        let cat = ejemplo::tienda();
        let t = traducir(Dialecto::Postgres, &e(Some("42P01"), None, "relation \"pedido\" does not exist"), Some(&cat));
        assert_eq!(t.categoria, CategoriaError::ObjetoInexistente);
        assert_eq!(t.titulo, "La tabla «pedido» no existe");
        assert_eq!(t.sugerencia.as_deref(), Some("¿Quería decir «pedidos»?"));
        let t = traducir(Dialecto::MySql, &e(Some("42S02"), Some(1146), "Table 'tienda.pedido' doesn't exist"), Some(&cat));
        assert_eq!(t.titulo, "La tabla «pedido» no existe");
        assert!(t.sugerencia.unwrap().contains("pedidos"));
        let t = traducir(Dialecto::SqlServer, &e(Some("42S02"), Some(208), "Invalid object name 'clientess'."), Some(&cat));
        assert_eq!(t.titulo, "La tabla «clientess» no existe");
        let t = traducir(Dialecto::Sqlite, &e(None, Some(1), "no such table: cliente"), Some(&cat));
        assert_eq!(t.titulo, "La tabla «cliente» no existe");
        assert!(t.sugerencia.unwrap().contains("clientes"));
        let t = traducir(Dialecto::Sqlite, &e(None, Some(1), "no such column: nombr"), Some(&cat));
        assert_eq!(t.titulo, "La columna «nombr» no existe");
        assert_eq!(t.sugerencia.as_deref(), Some("¿Quería decir «nombre»?"));
        let t = traducir(Dialecto::MySql, &e(None, Some(1054), "Unknown column 'totl' in 'field list'"), Some(&cat));
        assert_eq!(t.titulo, "La columna «totl» no existe");
        let t = traducir(Dialecto::SqlServer, &e(None, Some(207), "Invalid column name 'pai'."), Some(&cat));
        assert!(t.sugerencia.unwrap().contains("pais"));
        let t = traducir(Dialecto::Postgres, &e(Some("42703"), None, "column \"Nombre\" does not exist"), None);
        assert!(t.sugerencia.unwrap().contains("comillas dobles"));
    }

    #[test]
    fn restricciones() {
        let mut x = e(Some("23505"), None, "duplicate key value violates unique constraint \"clientes_email_key\"");
        x.detalle = Some("Key (email)=(ana@ejemplo.es) already exists.".into());
        let t = traducir(Dialecto::Postgres, &x, None);
        assert_eq!(t.categoria, CategoriaError::Restriccion);
        assert_eq!(t.titulo, "Valor repetido (email = ana@ejemplo.es)");
        assert!(t.explicacion.contains("clientes_email_key"));
        let t = traducir(Dialecto::MySql, &e(Some("23000"), Some(1062), "Duplicate entry 'ana@ejemplo.es' for key 'clientes.email'"), None);
        assert_eq!(t.titulo, "Valor repetido («ana@ejemplo.es»)");
        let t = traducir(Dialecto::SqlServer, &e(None, Some(2627), "Violation of PRIMARY KEY constraint 'PK_c'. Cannot insert duplicate key in object 'dbo.c'. The duplicate key value is (5)."), None);
        assert_eq!(t.titulo, "Valor repetido («5»)");
        let t = traducir(Dialecto::Sqlite, &e(None, Some(2067), "UNIQUE constraint failed: clientes.email"), None);
        assert_eq!(t.titulo, "Valor repetido (clientes.email)");
        let t = traducir(Dialecto::Postgres, &e(Some("23503"), None, "insert or update on table \"pedidos\" violates foreign key constraint \"pedidos_cliente_fk\""), None);
        assert_eq!(t.titulo, "La fila apunta a otra que no existe");
        assert!(t.explicacion.contains("pedidos_cliente_fk"));
        let t = traducir(Dialecto::Postgres, &e(Some("23503"), None, "update or delete on table \"clientes\" violates foreign key constraint \"x\" on table \"pedidos\""), None);
        assert_eq!(t.titulo, "Hay filas que dependen de esta");
        let t = traducir(Dialecto::MySql, &e(None, Some(1451), "Cannot delete or update a parent row"), None);
        assert_eq!(t.titulo, "Hay filas que dependen de esta");
        let t = traducir(Dialecto::SqlServer, &e(None, Some(547), "The DELETE statement conflicted with the REFERENCE constraint"), None);
        assert_eq!(t.titulo, "Hay filas que dependen de esta");
        let t = traducir(Dialecto::Sqlite, &e(None, Some(1299), "NOT NULL constraint failed: clientes.nombre"), None);
        assert_eq!(t.titulo, "Falta el valor de «nombre»");
        let t = traducir(Dialecto::MySql, &e(None, Some(1048), "Column 'nombre' cannot be null"), None);
        assert_eq!(t.titulo, "Falta el valor de «nombre»");
        let t = traducir(Dialecto::SqlServer, &e(None, Some(515), "Cannot insert the value NULL into column 'nombre', table 'tienda.dbo.clientes'"), None);
        assert_eq!(t.titulo, "Falta el valor de «nombre»");
    }

    #[test]
    fn sintaxis_conexion_y_bloqueos() {
        let t = traducir(Dialecto::MySql, &e(Some("42000"), Some(1064), "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near 'FORM clientes' at line 1"), None);
        assert_eq!(t.categoria, CategoriaError::Sintaxis);
        assert_eq!(t.titulo, "Error de sintaxis cerca de «FORM clientes»");
        let t = traducir(Dialecto::SqlServer, &e(None, Some(102), "Incorrect syntax near 'FORM'."), None);
        assert_eq!(t.titulo, "Error de sintaxis cerca de «FORM»");
        let t = traducir(Dialecto::Sqlite, &e(None, Some(1), "near \"FORM\": syntax error"), None);
        assert_eq!(t.titulo, "Error de sintaxis cerca de «FORM»");
        let mut x = e(Some("42601"), None, "syntax error at or near \"FORM\"");
        x.posicion = Some(10);
        let t = traducir(Dialecto::Postgres, &x, None);
        assert!(t.explicacion.contains("carácter 10"));
        for (d, x) in [
            (Dialecto::Postgres, e(Some("40P01"), None, "deadlock detected")),
            (Dialecto::MySql, e(None, Some(1213), "Deadlock found when trying to get lock")),
            (Dialecto::SqlServer, e(None, Some(1205), "Transaction was deadlocked")),
            (Dialecto::Sqlite, e(None, Some(5), "database is locked")),
        ] {
            let t = traducir(d, &x, None);
            assert_eq!(t.categoria, CategoriaError::Bloqueo, "{d}");
            assert!(t.reintentable);
        }
        let t = traducir(Dialecto::Postgres, &e(Some("08006"), None, "connection lost"), None);
        assert_eq!((t.categoria, t.reintentable), (CategoriaError::Conexion, true));
        let t = traducir(Dialecto::MySql, &e(None, Some(2013), "Lost connection to MySQL server during query"), None);
        assert_eq!(t.categoria, CategoriaError::Conexion);
        let t = traducir(Dialecto::Postgres, &e(Some("28P01"), None, "password authentication failed for user \"u\""), None);
        assert_eq!(t.categoria, CategoriaError::Autenticacion);
        let t = traducir(Dialecto::SqlServer, &e(None, Some(18456), "Login failed for user 'sa'."), None);
        assert_eq!(t.categoria, CategoriaError::Autenticacion);
        let t = traducir(Dialecto::Postgres, &e(Some("57014"), None, "canceling statement due to statement timeout"), None);
        assert_eq!(t.categoria, CategoriaError::TiempoAgotado);
        let t = traducir(Dialecto::Postgres, &e(Some("57014"), None, "canceling statement due to user request"), None);
        assert_eq!(t.categoria, CategoriaError::Cancelado);
        let t = traducir(Dialecto::MySql, &e(None, Some(1142), "SELECT command denied to user 'u'@'localhost' for table 'x'"), None);
        assert_eq!(t.categoria, CategoriaError::Permisos);
        let t = traducir(Dialecto::Postgres, &e(Some("25P02"), None, "current transaction is aborted"), None);
        assert!(t.sugerencia.unwrap().contains("ROLLBACK"));
        let t = traducir(Dialecto::Postgres, &e(Some("22P02"), None, "invalid input syntax for type integer: \"abc\""), None);
        assert_eq!(t.categoria, CategoriaError::TipoDeDatos);
        // Desconocido: se conserva el original.
        let x = e(Some("XX000"), Some(99999), "algo raro");
        let t = traducir(Dialecto::Postgres, &x, None);
        assert_eq!(t.categoria, CategoriaError::Otro);
        assert_eq!(t.original, x);
        // La pista del servidor, si no hay otra sugerencia.
        let mut x = e(Some("XX000"), None, "algo");
        x.pista = Some("Haga esto".into());
        assert_eq!(traducir(Dialecto::Postgres, &x, None).sugerencia.as_deref(), Some("Haga esto"));
    }

    #[test]
    fn sugiere_parecidos() {
        assert_eq!(parecidos("pedido", &["pedidos", "clientes", "productos"]), vec!["pedidos"]);
        assert!(parecidos("xyz", &["pedidos"]).is_empty());
    }
}
