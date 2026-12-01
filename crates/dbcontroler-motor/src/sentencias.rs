//! División y clasificación de sentencias para el motor.
//!
//! El trabajo lo hace el asistente ([`dbcontroler_sql::lexico::dividir_sentencias`]
//! y [`dbcontroler_sql::validacion::clasificar`]). El motor lo envuelve por
//! robustez: si el analizador fallara con un script inesperado (un pánico),
//! la sesión no se cae y se usa una división y una clasificación sencillas
//! que conocen textos, comentarios, `$$…$$`, `BEGIN … END`, `DELIMITER` y
//! `GO`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};

use dbcontroler_sql::lexico::Sentencia;
use dbcontroler_sql::validacion::ClaseSentencia;
use dbcontroler_sql::{Dialecto, Posicion};

// Si una función del asistente falla una vez, el resto de la vida del
// proceso se usa la versión sencilla (y no se llena el registro de avisos).
static FALLA_DIVIDIR: AtomicBool = AtomicBool::new(false);
static FALLA_CLASIFICAR: AtomicBool = AtomicBool::new(false);
static FALLA_VALIDAR: AtomicBool = AtomicBool::new(false);

/// Llama a `f` salvo que ya haya fallado antes; `None` si falla.
fn protegido<T>(fallo: &AtomicBool, f: impl FnOnce() -> T) -> Option<T> {
    if fallo.load(Ordering::Relaxed) {
        return None;
    }
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => Some(v),
        Err(_) => {
            fallo.store(true, Ordering::Relaxed);
            None
        }
    }
}

/// Divide un script en sentencias.
pub fn dividir(dialecto: Dialecto, script: &str) -> Vec<Sentencia> {
    protegido(&FALLA_DIVIDIR, || dbcontroler_sql::lexico::dividir_sentencias(dialecto, script))
        .unwrap_or_else(|| dividir_sencillo(dialecto, script))
}

/// Clasifica una sentencia (lectura, modificación, definición…).
pub fn clasificar(dialecto: Dialecto, sentencia: &str) -> ClaseSentencia {
    protegido(&FALLA_CLASIFICAR, || dbcontroler_sql::validacion::clasificar(dialecto, sentencia))
        .unwrap_or_else(|| clasificar_sencillo(sentencia))
}

/// Primera palabra significativa (sin comentarios ni paréntesis), en
/// mayúsculas.
pub fn primera_palabra(sql: &str) -> String {
    palabras(sql, 1).into_iter().next().unwrap_or_default()
}

/// Las `n` primeras palabras significativas en mayúsculas.
pub fn palabras(sql: &str, n: usize) -> Vec<String> {
    let mut r = Vec::new();
    let b = sql.as_bytes();
    let mut i = 0;
    while i < b.len() && r.len() < n {
        let c = b[i];
        if c == b'-' && b.get(i + 1) == Some(&b'-') || c == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
        } else if c == b'\'' || c == b'"' || c == b'`' || c == b'[' {
            let cierre = if c == b'[' { b']' } else { c };
            i += 1;
            while i < b.len() && b[i] != cierre {
                i += 1;
            }
            i += 1;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let inicio = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            r.push(sql[inicio..i].to_ascii_uppercase());
        } else {
            i += 1;
        }
    }
    r
}

/// Clasificación por palabras clave iniciales.
pub fn clasificar_sencillo(sql: &str) -> ClaseSentencia {
    let p = palabras(sql, 40);
    let Some(primera) = p.first() else { return ClaseSentencia::Otra };
    match primera.as_str() {
        "SELECT" | "SHOW" | "EXPLAIN" | "DESCRIBE" | "DESC" | "VALUES" | "TABLE" | "PRAGMA" => ClaseSentencia::Lectura,
        "WITH" => {
            if p.iter().any(|x| matches!(x.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE")) {
                ClaseSentencia::Modificacion
            } else {
                ClaseSentencia::Lectura
            }
        }
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "REPLACE" | "UPSERT" | "COPY" => ClaseSentencia::Modificacion,
        "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "COMMENT" => ClaseSentencia::Definicion,
        "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "END" => ClaseSentencia::Transaccion,
        _ => ClaseSentencia::Otra,
    }
}

/// Motivo para pedir confirmación si una sentencia puede destruir datos
/// (UPDATE o DELETE sin WHERE, DROP, TRUNCATE, ALTER … DROP). Usa la
/// validación del asistente y, además, una comprobación propia por
/// palabras clave, para que la fachada no dependa de la interfaz.
pub fn peligrosa(dialecto: Dialecto, sql: &str) -> Option<String> {
    let catalogo = dbcontroler_sql::Catalogo::vacio(dialecto);
    let opciones = dbcontroler_sql::validacion::OpcionesValidacion::default();
    if let Some(d) = protegido(&FALLA_VALIDAR, || dbcontroler_sql::validacion::validar(&catalogo, sql, &opciones))
        && let Some(p) = d.iter().find(|d| d.severidad == dbcontroler_sql::validacion::Severidad::Peligro)
    {
        return Some(p.mensaje.clone());
    }
    peligrosa_sencilla(sql)
}

/// Comprobación por palabras clave de [`peligrosa`].
pub fn peligrosa_sencilla(sql: &str) -> Option<String> {
    let p = palabras(sql, usize::MAX);
    let primera = p.first()?.as_str();
    let tiene = |x: &str| p.iter().any(|w| w == x);
    match primera {
        "DELETE" if !tiene("WHERE") => Some("DELETE sin WHERE: borrará todas las filas de la tabla".into()),
        "UPDATE" if !tiene("WHERE") => Some("UPDATE sin WHERE: cambiará todas las filas de la tabla".into()),
        "DROP" => Some(format!("DROP {}: borra el objeto y todo su contenido", p.get(1).map(String::as_str).unwrap_or(""))),
        "TRUNCATE" => Some("TRUNCATE: vacía la tabla sin posibilidad de deshacer".into()),
        "ALTER" if tiene("DROP") => Some("ALTER … DROP: borra una parte de la estructura y sus datos".into()),
        "WITH" if (tiene("DELETE") || tiene("UPDATE")) && !tiene("WHERE") => {
            Some("modificación sin WHERE: afectará a todas las filas".into())
        }
        _ => None,
    }
}

/// Clase de una sentencia para las comprobaciones de seguridad (solo
/// lectura y confirmación en producción). Parte de [`clasificar`] y la
/// endurece donde la clasificación por la primera palabra se queda corta:
///
/// * SQL Server: un lote T-SQL no necesita punto y coma entre sentencias
///   (`SELECT 1 DELETE FROM t`), así que cualquier palabra clave que
///   modifique en cualquier parte del texto cuenta, igual que
///   `SELECT … INTO` (crea una tabla) o `EXEC`.
/// * `set_config(…)` en PostgreSQL y `READ WRITE` en una transacción
///   quitan la protección de solo lectura del servidor.
pub fn clasificar_seguro(dialecto: Dialecto, sql: &str) -> ClaseSentencia {
    let clase = clasificar(dialecto, sql);
    if matches!(clase, ClaseSentencia::Modificacion | ClaseSentencia::Definicion) {
        return clase;
    }
    let p = palabras(sql, usize::MAX);
    let tiene = |x: &str| p.iter().any(|w| w == x);
    if p.windows(2).any(|w| w[0] == "READ" && w[1] == "WRITE") || tiene("SET_CONFIG") {
        return ClaseSentencia::Modificacion;
    }
    if dialecto == Dialecto::SqlServer {
        const MODIFICAN: &[&str] = &[
            "INSERT", "UPDATE", "DELETE", "MERGE", "TRUNCATE", "EXEC", "EXECUTE", "GRANT", "REVOKE", "DENY", "BULK", "BACKUP",
            "RESTORE", "DBCC", "KILL", "SHUTDOWN", "RECONFIGURE", "WRITETEXT", "UPDATETEXT", "OPENROWSET", "OPENQUERY",
        ];
        const DEFINEN: &[&str] = &["CREATE", "ALTER", "DROP", "INTO"];
        if p.iter().any(|w| MODIFICAN.contains(&w.as_str())) {
            return ClaseSentencia::Modificacion;
        }
        if p.iter().any(|w| DEFINEN.contains(&w.as_str())) {
            return ClaseSentencia::Definicion;
        }
    }
    clase
}

/// ¿Es una orden `SET` inofensiva? Se admiten las variables de usuario
/// (`SET @x = …`) y una lista cerrada de ajustes de la sesión (juego de
/// caracteres, zona horaria, esquema de búsqueda, formatos, tiempos de
/// espera…). Nunca `SET PASSWORD`, `SET GLOBAL`/`PERSIST`, `SET … TRANSACTION`,
/// `default_transaction_read_only`, `ROLE` ni `SESSION AUTHORIZATION`.
pub fn set_inofensivo(sql: &str) -> bool {
    let p = palabras(sql, 64);
    if p.first().map(String::as_str) != Some("SET") {
        return false;
    }
    const PROHIBIDAS: &[&str] = &[
        "GLOBAL",
        "PERSIST",
        "PERSIST_ONLY",
        "PASSWORD",
        "TRANSACTION",
        "CHARACTERISTICS",
        "ROLE",
        "AUTHORIZATION",
        "DEFAULT_TRANSACTION_READ_ONLY",
        "TRANSACTION_READ_ONLY",
        "TX_READ_ONLY",
        "READ_ONLY",
        "SQL_LOG_BIN",
        "SESSION_REPLICATION_ROLE",
        "IDENTITY_INSERT",
        "CONTEXT_INFO",
    ];
    if p.iter().any(|w| PROHIBIDAS.contains(&w.as_str())) {
        return false;
    }
    let tras = sql.trim_start();
    if tras.len() >= 3 && tras[..3].eq_ignore_ascii_case("SET") {
        let resto = tras[3..].trim_start();
        if resto.starts_with('@') && !resto.starts_with("@@") {
            return true;
        }
    }
    let mut i = 1;
    if matches!(p.get(1).map(String::as_str), Some("SESSION" | "LOCAL")) {
        i = 2;
    }
    let Some(nombre) = p.get(i) else { return false };
    const PERMITIDAS: &[&str] = &[
        "NAMES", "CHARACTER", "CHARSET", "SEARCH_PATH", "SCHEMA", "TIME", "TIME_ZONE", "TIMEZONE", "DATESTYLE", "INTERVALSTYLE",
        "CLIENT_ENCODING", "APPLICATION_NAME", "STATEMENT_TIMEOUT", "LOCK_TIMEOUT", "IDLE_IN_TRANSACTION_SESSION_TIMEOUT",
        "EXTRA_FLOAT_DIGITS", "BYTEA_OUTPUT", "WORK_MEM", "RANDOM_PAGE_COST", "JIT", "CLIENT_MIN_MESSAGES", "SQL_MODE",
        "CHARACTER_SET_CLIENT", "CHARACTER_SET_RESULTS", "CHARACTER_SET_CONNECTION", "COLLATION_CONNECTION",
        "MAX_EXECUTION_TIME", "SQL_SELECT_LIMIT", "GROUP_CONCAT_MAX_LEN", "NET_READ_TIMEOUT", "NET_WRITE_TIMEOUT",
        "WAIT_TIMEOUT", "LC_TIME_NAMES", "NOCOUNT", "LANGUAGE", "DATEFORMAT", "DATEFIRST", "STATISTICS", "SHOWPLAN_ALL",
        "SHOWPLAN_TEXT", "SHOWPLAN_XML", "ANSI_NULLS", "ANSI_PADDING", "ANSI_WARNINGS", "ARITHABORT",
        "CONCAT_NULL_YIELDS_NULL", "QUOTED_IDENTIFIER", "TEXTSIZE", "DEADLOCK_PRIORITY", "ROWCOUNT", "XACT_ABORT",
        "NUMERIC_ROUNDABORT", "FMTONLY",
    ];
    PERMITIDAS.contains(&nombre.as_str()) || nombre.starts_with("ENABLE_")
}

/// Texto para el historial sin las contraseñas escritas en el SQL: el
/// literal se cambia por `'***'` en `PASSWORD '…'`, `PASSWORD('…')`,
/// `WITH PASSWORD = '…'` (también `N'…'`), `IDENTIFIED [WITH …] BY '…'`,
/// `IDENTIFIED WITH … AS '…'`, `… REPLACE '…'` tras `IDENTIFIED` y
/// `SET PASSWORD [FOR cuenta] = '…'`, `OLD_PASSWORD`, `MASTER_PASSWORD`,
/// `SOURCE_PASSWORD`, `SECRET` e `IDENTIFIED VIA … USING '…'`, también con
/// los literales `E'…'`, `U&'…'` y `$$…$$`. Los identificadores entre
/// acentos graves o corchetes (`` `o'neil` ``, `[o'neil]`) no abren
/// literales y los comentarios no cuentan.
pub fn ocultar_claves(sql: &str) -> String {
    let c: Vec<char> = sql.chars().collect();
    let mut r = String::with_capacity(sql.len());
    // Últimas piezas de la sentencia: palabras en mayúsculas, «=», «LIT»
    // (un literal que no era contraseña) e «ID» (identificador citado).
    let mut ultimas: Vec<String> = Vec::new();
    let anotar = |ultimas: &mut Vec<String>, t: String| {
        ultimas.push(t);
        if ultimas.len() > 12 {
            ultimas.remove(0);
        }
    };
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        // Comentarios: se copian sin tocar el contexto.
        if ch == '-' && c.get(i + 1) == Some(&'-') {
            let fin = c[i..].iter().position(|&x| x == '\n').map_or(c.len(), |k| i + k);
            r.extend(&c[i..fin]);
            i = fin;
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'*') {
            let mut fin = c.len();
            let mut k = i + 2;
            while k + 1 < c.len() {
                if c[k] == '*' && c[k + 1] == '/' {
                    fin = k + 2;
                    break;
                }
                k += 1;
            }
            r.extend(&c[i..fin]);
            i = fin;
            continue;
        }
        // Texto entre dólares de PostgreSQL: `$$…$$` o `$marca$…$marca$`.
        if ch == '$' {
            let mut k = i + 1;
            while k < c.len() && (c[k].is_alphanumeric() || c[k] == '_') {
                k += 1;
            }
            if k < c.len() && c[k] == '$' && !c[i + 1..k].first().is_some_and(|x| x.is_ascii_digit()) {
                let marca: Vec<char> = c[i..=k].to_vec();
                let inicio = k + 1;
                let mut fin = None;
                let mut m = inicio;
                while m + marca.len() <= c.len() {
                    if c[m..m + marca.len()] == marca[..] {
                        fin = Some(m);
                        break;
                    }
                    m += 1;
                }
                let fin = fin.unwrap_or(c.len());
                let cierre = (fin + marca.len()).min(c.len());
                if es_clave(&ultimas, ultimas.len()) {
                    r.extend(&marca);
                    r.push_str("***");
                    r.extend(&marca);
                } else {
                    r.extend(&c[i..cierre]);
                }
                anotar(&mut ultimas, "LIT".into());
                i = cierre;
                continue;
            }
        }
        if ch.is_alphabetic() || ch == '_' {
            let inicio = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            let w: String = c[inicio..i].iter().collect();
            r.push_str(&w);
            anotar(&mut ultimas, w.to_uppercase());
            continue;
        }
        // Identificadores citados: se copian enteros.
        if ch == '`' || ch == '[' {
            let cierre = if ch == '`' { '`' } else { ']' };
            let mut j = i + 1;
            while j < c.len() {
                if c[j] == cierre {
                    if c.get(j + 1) == Some(&cierre) {
                        j += 2;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            r.extend(&c[i..(j + 1).min(c.len())]);
            anotar(&mut ultimas, "ID".into());
            i = j + 1;
            continue;
        }
        if ch == '\'' || ch == '"' {
            let mut j = i + 1;
            while j < c.len() {
                if c[j] == ch {
                    if c.get(j + 1) == Some(&ch) {
                        j += 2;
                        continue;
                    }
                    break;
                }
                if c[j] == '\\' {
                    j += 1;
                }
                j += 1;
            }
            // Prefijos pegados a la comilla (`N'…'`, `E'…'`, `U&'…'`): no
            // cuentan.
            let mut n = ultimas.len();
            if n > 0 && i > 0 && matches!(ultimas[n - 1].as_str(), "N" | "E" | "U") && (c[i - 1].is_alphabetic() || c[i - 1] == '&') {
                n -= 1;
            }
            if es_clave(&ultimas, n) {
                r.push(ch);
                r.push_str("***");
                r.push(ch);
            } else {
                r.extend(&c[i..(j + 1).min(c.len())]);
            }
            anotar(&mut ultimas, "LIT".into());
            i = j + 1;
            continue;
        }
        match ch {
            '=' => anotar(&mut ultimas, "=".into()),
            '&' => {}
            // Fin de sentencia o de lista: se empieza de nuevo.
            ';' | ',' | ')' => ultimas.clear(),
            _ => {}
        }
        r.push(ch);
        i += 1;
    }
    r
}

/// ¿Es una contraseña el literal que viene tras las `n` primeras piezas?
fn es_clave(ultimas: &[String], n: usize) -> bool {
    let previas = &ultimas[..n.min(ultimas.len())];
    let ultima = previas.last().map(String::as_str);
    let penultima = n.checked_sub(2).and_then(|k| previas.get(k)).map(String::as_str);
    let palabra_clave = |w: Option<&str>| w.is_some_and(|w| w == "PASSWORD" || w == "SECRET" || w.ends_with("_PASSWORD"));
    let identificado = previas.iter().any(|w| w == "IDENTIFIED");
    let set_password = previas.windows(2).any(|w| w[0] == "SET" && w[1] == "PASSWORD");
    palabra_clave(ultima)
        || (ultima == Some("=") && (palabra_clave(penultima) || set_password))
        || (matches!(ultima, Some("BY" | "AS" | "REPLACE" | "USING")) && identificado)
}

/// ¿Es una lectura según la clase? (Para las conexiones de solo lectura).
pub fn es_lectura(clase: ClaseSentencia) -> bool {
    matches!(clase, ClaseSentencia::Lectura)
}

/// División sencilla (ver la cabecera del módulo).
pub fn dividir_sencillo(dialecto: Dialecto, script: &str) -> Vec<Sentencia> {
    let b = script.as_bytes();
    let mut r = Vec::new();
    let mut inicio = 0usize;
    let mut i = 0usize;
    let mut delimitador: Vec<u8> = b";".to_vec();
    let mut profundidad_bloque = 0i32;
    let mut inicio_linea = true;
    let es_mysql = matches!(dialecto, Dialecto::MySql | Dialecto::MariaDb);

    let cerrar = |desde: usize, hasta: usize, r: &mut Vec<Sentencia>| {
        let trozo = &script[desde..hasta];
        let recortado = trozo.trim();
        if recortado.is_empty() {
            return;
        }
        let ini = desde + (trozo.len() - trozo.trim_start().len());
        let fin = ini + recortado.len();
        r.push(Sentencia { texto: recortado.to_string(), rango: ini..fin, posicion: posicion(script, ini) });
    };

    while i < b.len() {
        let c = b[i];
        // Órdenes de línea: GO (SQL Server) y DELIMITER (MySQL).
        if inicio_linea {
            let resto_linea_fin = script[i..].find('\n').map_or(b.len(), |n| i + n);
            let linea = script[i..resto_linea_fin].trim();
            if dialecto == Dialecto::SqlServer {
                let mayus = linea.to_ascii_uppercase();
                let mut partes = mayus.split_whitespace();
                if partes.next() == Some("GO") && partes.clone().all(|x| x.chars().all(|c| c.is_ascii_digit())) && partes.count() <= 1 {
                    cerrar(inicio, i, &mut r);
                    i = resto_linea_fin;
                    inicio = i;
                    continue;
                }
            }
            if es_mysql && linea.len() > 10 && linea[..10].eq_ignore_ascii_case("DELIMITER ") {
                cerrar(inicio, i, &mut r);
                delimitador = linea[10..].trim().as_bytes().to_vec();
                if delimitador.is_empty() {
                    delimitador = b";".to_vec();
                }
                i = resto_linea_fin;
                inicio = i;
                continue;
            }
        }
        inicio_linea = false;
        match c {
            b'\n' => {
                inicio_linea = true;
                i += 1;
            }
            b'\'' | b'"' | b'`' => {
                i = saltar_cita(b, i, c, es_mysql && c != b'`');
            }
            b'[' if dialecto == Dialecto::SqlServer => {
                i = saltar_cita(b, i, b']', false);
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'#' if es_mysql => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(b.len());
            }
            b'$' if dialecto == Dialecto::Postgres => {
                // $etiqueta$ … $etiqueta$
                let mut j = i + 1;
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                    j += 1;
                }
                if j < b.len() && b[j] == b'$' && !(j > i + 1 && b[i + 1].is_ascii_digit()) {
                    let etiqueta = &script[i..=j];
                    match script[j + 1..].find(etiqueta) {
                        Some(n) => i = j + 1 + n + etiqueta.len(),
                        None => i = b.len(),
                    }
                } else {
                    i += 1;
                }
            }
            _ if c.is_ascii_alphabetic() => {
                let ini = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let palabra = script[ini..i].to_ascii_uppercase();
                if delimitador == b";" && matches!(dialecto, Dialecto::Sqlite | Dialecto::MySql | Dialecto::MariaDb) {
                    // BEGIN … END dentro de CREATE TRIGGER/PROCEDURE.
                    let cabecera = palabras(&script[inicio..], 6);
                    let es_cuerpo = cabecera.first().is_some_and(|p| p == "CREATE")
                        && cabecera.iter().any(|p| matches!(p.as_str(), "TRIGGER" | "PROCEDURE" | "FUNCTION" | "EVENT"));
                    if es_cuerpo {
                        if palabra == "BEGIN" || (palabra == "CASE" && profundidad_bloque > 0) {
                            profundidad_bloque += 1;
                        } else if palabra == "END" && profundidad_bloque > 0 {
                            profundidad_bloque -= 1;
                        }
                    }
                }
            }
            _ => {
                if profundidad_bloque == 0 && b[i..].starts_with(&delimitador) {
                    cerrar(inicio, i, &mut r);
                    i += delimitador.len();
                    inicio = i;
                } else {
                    i += 1;
                }
            }
        }
    }
    cerrar(inicio, b.len(), &mut r);
    r
}

fn saltar_cita(b: &[u8], i: usize, cierre: u8, barra_escapa: bool) -> usize {
    let mut j = i + 1;
    while j < b.len() {
        if barra_escapa && b[j] == b'\\' {
            j += 2;
            continue;
        }
        if b[j] == cierre {
            if b.get(j + 1) == Some(&cierre) && cierre != b']' {
                j += 2;
                continue;
            }
            return j + 1;
        }
        j += 1;
    }
    b.len()
}

fn posicion(texto: &str, byte: usize) -> Posicion {
    let antes = &texto[..byte];
    let linea = antes.matches('\n').count() as u32 + 1;
    let columna = antes.rsplit('\n').next().map_or(0, |l| l.chars().count()) as u32 + 1;
    Posicion { linea, columna }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn textos(d: Dialecto, s: &str) -> Vec<String> {
        dividir_sencillo(d, s).into_iter().map(|s| s.texto).collect()
    }

    #[test]
    fn seguridad_por_sentencia() {
        use ClaseSentencia::*;
        // T-SQL sin punto y coma: el DELETE o el DROP del mismo lote cuentan.
        assert_eq!(dividir(Dialecto::SqlServer, "SELECT 1\nDELETE FROM clientes").len(), 1);
        assert_eq!(clasificar_seguro(Dialecto::SqlServer, "SELECT 1\nDELETE FROM clientes"), Modificacion);
        assert_eq!(clasificar_seguro(Dialecto::SqlServer, "SELECT 1 DROP TABLE clientes"), Definicion);
        assert_eq!(clasificar_seguro(Dialecto::SqlServer, "SELECT * INTO copia FROM clientes"), Definicion);
        assert_eq!(clasificar_seguro(Dialecto::SqlServer, "SELECT [delete] FROM t WHERE x = 'UPDATE'"), Lectura);
        assert_eq!(clasificar_seguro(Dialecto::Postgres, "SELECT set_config('default_transaction_read_only', 'off', false)"), Modificacion);
        assert_eq!(clasificar_seguro(Dialecto::Postgres, "BEGIN READ WRITE"), Modificacion);
        assert_eq!(clasificar_seguro(Dialecto::Postgres, "SELECT 1"), Lectura);
        // SET: solo los inofensivos.
        assert!(set_inofensivo("SET search_path = ventas"));
        assert!(set_inofensivo("SET NAMES utf8mb4"));
        assert!(set_inofensivo("SET @total = 5"));
        assert!(set_inofensivo("SET SESSION time_zone = '+01:00'"));
        assert!(!set_inofensivo("SET PASSWORD = PASSWORD('x')"));
        assert!(!set_inofensivo("SET GLOBAL max_connections = 10"));
        assert!(!set_inofensivo("SET @@global.max_connections = 10"));
        assert!(!set_inofensivo("SET SESSION TRANSACTION READ WRITE"));
        assert!(!set_inofensivo("SET default_transaction_read_only = off"));
        assert!(!set_inofensivo("SET ROLE admin"));
        assert!(!set_inofensivo("SET @a = 1, GLOBAL x = 1"));
    }

    #[test]
    fn claves_fuera_del_historial() {
        assert_eq!(ocultar_claves("ALTER USER ana PASSWORD 'secreta'"), "ALTER USER ana PASSWORD '***'");
        assert_eq!(ocultar_claves("CREATE USER 'ana'@'%' IDENTIFIED BY 'x''y'"), "CREATE USER 'ana'@'%' IDENTIFIED BY '***'");
        assert_eq!(ocultar_claves("SET PASSWORD = PASSWORD('nueva')"), "SET PASSWORD = PASSWORD('***')");
        assert_eq!(ocultar_claves("CREATE LOGIN ana WITH PASSWORD = 'Abc1!'"), "CREATE LOGIN ana WITH PASSWORD = '***'");
        assert_eq!(ocultar_claves("CREATE LOGIN [ana] WITH PASSWORD = N'Abc1!', CHECK_POLICY = ON"), "CREATE LOGIN [ana] WITH PASSWORD = N'***', CHECK_POLICY = ON");
        assert_eq!(
            ocultar_claves("ALTER USER 'a'@'%' IDENTIFIED WITH caching_sha2_password BY 'x'"),
            "ALTER USER 'a'@'%' IDENTIFIED WITH caching_sha2_password BY '***'"
        );
        assert_eq!(ocultar_claves("CREATE USER a IDENTIFIED WITH mysql_native_password AS '*ABC'"), "CREATE USER a IDENTIFIED WITH mysql_native_password AS '***'");
        assert_eq!(ocultar_claves("CREATE ROLE \"r\" LOGIN ENCRYPTED PASSWORD 'x' VALID UNTIL '2030-01-01'"), "CREATE ROLE \"r\" LOGIN ENCRYPTED PASSWORD '***' VALID UNTIL '2030-01-01'");
        assert_eq!(ocultar_claves("SELECT N'hola' AS saludo"), "SELECT N'hola' AS saludo");
        assert_eq!(ocultar_claves("SET PASSWORD FOR 'ana'@'%' = 'secreto3'"), "SET PASSWORD FOR 'ana'@'%' = '***'");
        assert_eq!(ocultar_claves("SET PASSWORD = 'x'"), "SET PASSWORD = '***'");
        assert_eq!(ocultar_claves("CREATE USER `o'neil`@`%` IDENTIFIED BY 'secreto1'"), "CREATE USER `o'neil`@`%` IDENTIFIED BY '***'");
        assert_eq!(ocultar_claves("CREATE LOGIN [o'neil] WITH PASSWORD = 'secreto2'"), "CREATE LOGIN [o'neil] WITH PASSWORD = '***'");
        assert_eq!(ocultar_claves("ALTER USER u IDENTIFIED BY 'nueva' REPLACE 'vieja'"), "ALTER USER u IDENTIFIED BY '***' REPLACE '***'");
        assert_eq!(ocultar_claves("SELECT a FROM t WHERE b = 'x'; SET PASSWORD = 'y'"), "SELECT a FROM t WHERE b = 'x'; SET PASSWORD = '***'");
        assert_eq!(ocultar_claves("SELECT `password`, 'x' FROM t"), "SELECT `password`, 'x' FROM t");
        assert_eq!(ocultar_claves("ALTER ROLE r PASSWORD $$s5$$"), "ALTER ROLE r PASSWORD $$***$$");
        assert_eq!(ocultar_claves("ALTER ROLE r PASSWORD $t$s5$t$; SELECT $$x$$"), "ALTER ROLE r PASSWORD $t$***$t$; SELECT $$x$$");
        assert_eq!(ocultar_claves("ALTER ROLE r PASSWORD E's6'"), "ALTER ROLE r PASSWORD E'***'");
        assert_eq!(ocultar_claves("ALTER ROLE r PASSWORD U&'s6'"), "ALTER ROLE r PASSWORD U&'***'");
        assert_eq!(ocultar_claves("CREATE USER u IDENTIFIED VIA ed25519 USING 'h'"), "CREATE USER u IDENTIFIED VIA ed25519 USING '***'");
        assert_eq!(
            ocultar_claves("ALTER LOGIN x WITH PASSWORD='n' OLD_PASSWORD='s8'"),
            "ALTER LOGIN x WITH PASSWORD='***' OLD_PASSWORD='***'"
        );
        assert_eq!(ocultar_claves("CHANGE MASTER TO MASTER_PASSWORD='s9'"), "CHANGE MASTER TO MASTER_PASSWORD='***'");
        assert_eq!(ocultar_claves("CREATE DATABASE SCOPED CREDENTIAL c WITH IDENTITY = 'i', SECRET = 's10'"), "CREATE DATABASE SCOPED CREDENTIAL c WITH IDENTITY = 'i', SECRET = '***'");
        assert_eq!(ocultar_claves("ALTER ROLE r PASSWORD /* nota */ 's'"), "ALTER ROLE r PASSWORD /* nota */ '***'");
        assert_eq!(ocultar_claves("-- it's mine\nALTER ROLE x PASSWORD 's11'"), "-- it's mine\nALTER ROLE x PASSWORD '***'");
        assert_eq!(ocultar_claves("SELECT $1, price$ FROM t"), "SELECT $1, price$ FROM t");
        assert_eq!(ocultar_claves("CREATE USER u IDENTIFIED BY \"x\""), "CREATE USER u IDENTIFIED BY \"***\"");
        assert_eq!(ocultar_claves("SELECT 'PASSWORD' FROM t WHERE a = 'b'"), "SELECT 'PASSWORD' FROM t WHERE a = 'b'");
    }

    #[test]
    fn divide_con_textos_y_comentarios() {
        let v = textos(Dialecto::Postgres, "SELECT ';' ; -- a;b\nSELECT $$x;y$$; /* ; */ SELECT 3");
        assert_eq!(v, vec!["SELECT ';'", "-- a;b\nSELECT $$x;y$$", "/* ; */ SELECT 3"]);
    }

    #[test]
    fn divide_go_y_delimiter() {
        assert_eq!(textos(Dialecto::SqlServer, "SELECT 1\nGO\nSELECT 2\ngo 3\n"), vec!["SELECT 1", "SELECT 2"]);
        let m = textos(Dialecto::MySql, "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; END//\nDELIMITER ;\nCALL p();");
        assert_eq!(m, vec!["CREATE PROCEDURE p() BEGIN SELECT 1; END", "CALL p()"]);
        let s = textos(Dialecto::Sqlite, "CREATE TRIGGER t AFTER INSERT ON a BEGIN UPDATE b SET x=1; END; SELECT 1");
        assert_eq!(s.len(), 2, "{s:?}");
    }

    #[test]
    fn clasifica() {
        assert_eq!(clasificar_sencillo("  -- x\n select 1"), ClaseSentencia::Lectura);
        assert_eq!(clasificar_sencillo("WITH a AS (SELECT 1) DELETE FROM t"), ClaseSentencia::Modificacion);
        assert_eq!(clasificar_sencillo("drop table x"), ClaseSentencia::Definicion);
        assert_eq!(clasificar_sencillo("BEGIN"), ClaseSentencia::Transaccion);
        assert_eq!(primera_palabra("(SELECT 1)"), "SELECT");
        assert!(peligrosa_sencilla("delete from t").is_some());
        assert!(peligrosa_sencilla("DELETE FROM t WHERE id = 1").is_none());
        assert!(peligrosa_sencilla("UPDATE t SET a = 'WHERE'").is_some());
        assert!(peligrosa_sencilla("drop table x").unwrap().contains("TABLE"));
        assert!(peligrosa_sencilla("SELECT 1").is_none());
    }
}
