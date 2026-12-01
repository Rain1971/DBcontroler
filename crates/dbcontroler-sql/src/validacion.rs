//! Validación previa a la ejecución, con mensajes en español.
//!
//! El editor la ejecuta al escribir (con una espera de 300 ms) para
//! subrayar, y la ventana de ejecución la repite antes de enviar la
//! consulta: si hay diagnósticos con [`Severidad::Peligro`] se pide
//! confirmación (y siempre en conexiones de producción).

use serde::{Deserialize, Serialize};

use sqlparser::ast::{
    AssignmentTarget, BinaryOperator, Expr, FromTable, Function, FunctionArg, FunctionArgExpr, FunctionArguments,
    GroupByExpr, Ident, JoinConstraint, JoinOperator, ObjectName, OrderBy, OrderByKind, Query, Select, SelectItem,
    SelectItemQualifiedWildcardKind, SetExpr, Spanned, Statement, TableAlias, TableFactor, TableObject,
    TableWithJoins, UpdateTableFromKind, Value,
};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Span;

use crate::analisis::{Analisis, TablaTexto};
use crate::catalogo::TablaCat;
use crate::completado::miles;
use crate::dialecto::FormaLimite;
use crate::errores::parecidos;
use crate::lexico::{ClaseToken, MapaPosiciones, dividir_sentencias, tokenizar};
use crate::{Catalogo, Dialecto, Error, Rango};

/// Gravedad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Severidad {
    /// Sugerencia de estilo o rendimiento.
    Consejo,
    /// Probablemente no es lo que se quiere.
    Aviso,
    /// La consulta fallará (sintaxis, objeto inexistente).
    Error,
    /// La consulta funcionará pero puede destruir datos: hay que confirmar.
    Peligro,
}

/// Código estable de cada comprobación (las preferencias permiten
/// desactivarlas una a una).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CodigoDiagnostico {
    Sintaxis,
    UpdateSinWhere,
    DeleteSinWhere,
    /// `TRUNCATE` o `DROP` de tablas, esquemas o bases.
    Destructiva,
    /// `SELECT *` sobre una tabla con muchas filas sin `LIMIT`.
    SelectAsteriscoGrande,
    /// Tablas en FROM sin condición que las una.
    ProductoCartesiano,
    TablaInexistente,
    ColumnaInexistente,
    ColumnaAmbigua,
    /// Comparación con `= NULL` en vez de `IS NULL`.
    IgualNulo,
    /// Columna en SELECT que no está en GROUP BY ni agregada.
    FaltaEnGroupBy,
    /// `NOT IN (subconsulta)` con columnas que admiten nulos.
    NotInConNulos,
    /// `LIKE '%…'` que impide usar índices (consejo).
    LikeSinIndice,
    /// `ORDER BY` sin `LIMIT` en una tabla grande dentro de una subconsulta.
    OrdenInnecesario,
}

/// Arreglo automático que la interfaz ofrece como botón.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arreglo {
    /// Texto del botón: «Añadir LIMIT 1000».
    pub titulo: String,
    pub rango: Rango,
    pub reemplazo: String,
}

/// Diagnóstico.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostico {
    pub codigo: CodigoDiagnostico,
    pub severidad: Severidad,
    /// Frase corta: «UPDATE sin WHERE: cambiará todas las filas de pedidos».
    pub mensaje: String,
    /// Explicación más larga y qué hacer.
    pub ayuda: Option<String>,
    pub rango: Rango,
    pub arreglos: Vec<Arreglo>,
}

/// Opciones de la validación.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpcionesValidacion {
    /// A partir de cuántas filas aproximadas una tabla es «grande».
    pub filas_tabla_grande: u64,
    /// Comprobaciones desactivadas por el usuario.
    pub desactivadas: Vec<CodigoDiagnostico>,
}

impl Default for OpcionesValidacion {
    fn default() -> Self {
        OpcionesValidacion { filas_tabla_grande: 100_000, desactivadas: Vec::new() }
    }
}

/// Valida un script entero (todas sus sentencias). Los rangos son del
/// script original.
///
/// Sin catálogo (o con un catálogo vacío) se hacen solo las comprobaciones
/// que no dependen del esquema: sintaxis, UPDATE y DELETE sin WHERE,
/// sentencias destructivas, `= NULL`, producto cartesiano, GROUP BY
/// incompleto, LIKE con comodín delante y ORDER BY innecesario. Con
/// catálogo se añaden las tablas y columnas inexistentes o ambiguas, el
/// `SELECT *` sobre tablas grandes y `NOT IN` con nulos.
pub fn validar(catalogo: &Catalogo, sql: &str, opciones: &OpcionesValidacion) -> Vec<Diagnostico> {
    let d = catalogo.dialecto;
    let sentencias = dividir_sentencias(d, sql);
    // Tablas y vistas que crea el propio script (no estarán en el catálogo).
    let mut creadas: Vec<String> = Vec::new();
    for s in &sentencias {
        creadas.extend(objetos_creados(d, &s.texto));
    }
    let mut r = Vec::new();
    for s in &sentencias {
        validar_sentencia(catalogo, &s.texto, s.rango.start, opciones, &creadas, &mut r);
    }
    r.retain(|x| !opciones.desactivadas.contains(&x.codigo));
    r.sort_by(|a, b| a.rango.start.cmp(&b.rango.start).then(b.severidad.cmp(&a.severidad)));
    r.dedup_by(|a, b| a.codigo == b.codigo && a.rango == b.rango);
    r
}

/// Nombres (en minúsculas) de las tablas y vistas que crea una sentencia.
fn objetos_creados(d: Dialecto, s: &str) -> Vec<String> {
    let a = Analisis::new(d, s);
    let mut v = Vec::new();
    let n = a.sig.len();
    if a.es(0, "CREATE") {
        let mut k = 1;
        while k < n && !a.es(k, "TABLE") && !a.es(k, "VIEW") && k < 6 {
            k += 1;
        }
        if a.es(k, "TABLE") || a.es(k, "VIEW") {
            k += 1;
            if a.es(k, "IF") {
                k += 3;
            }
            let mut ultimo = None;
            while k < n && a.t(k).es_palabra() {
                ultimo = Some(a.t(k).valor.to_lowercase());
                if k + 1 < n && a.t(k + 1).es_signo(".") {
                    k += 2;
                } else {
                    break;
                }
            }
            v.extend(ultimo);
        }
    }
    // SELECT … INTO nueva (SQL Server, PostgreSQL)
    if matches!(d, Dialecto::SqlServer | Dialecto::Postgres) && a.es(0, "SELECT") {
        for k in 0..n {
            if a.prof[k] == 0 && a.es(k, "INTO") && k + 1 < n && a.t(k + 1).es_palabra() {
                v.push(a.t(k + 1).valor.to_lowercase());
            }
        }
    }
    v
}

fn validar_sentencia(
    cat: &Catalogo,
    texto: &str,
    base: usize,
    op: &OpcionesValidacion,
    creadas: &[String],
    r: &mut Vec<Diagnostico>,
) {
    let d = cat.dialecto;
    let a = Analisis::new(d, texto);
    if a.sig.is_empty() {
        return;
    }
    let desplazar = |x: Rango| x.start + base..x.end + base;
    let mut sintaxis_ok = true;

    // 1. Textos, identificadores o comentarios sin cerrar.
    if let Err(Error::Sintaxis { mensaje, rango, .. }) = tokenizar(d, texto) {
        let rango = rango.unwrap_or(0..texto.len());
        let fin = (rango.start + 1..=texto.len()).find(|&i| texto.is_char_boundary(i)).unwrap_or(texto.len());
        r.push(Diagnostico {
            codigo: CodigoDiagnostico::Sintaxis,
            severidad: Severidad::Error,
            mensaje: primera_mayuscula(&mensaje),
            ayuda: Some("Todo lo que va detrás se toma como parte del texto o del comentario.".into()),
            rango: desplazar(rango.start..fin),
            arreglos: Vec::new(),
        });
        sintaxis_ok = false;
    }

    // 2. Paréntesis.
    let mut abiertos: Vec<usize> = Vec::new();
    for k in 0..a.sig.len() {
        let t = a.t(k);
        if t.es_signo("(") {
            abiertos.push(k);
        } else if t.es_signo(")") && abiertos.pop().is_none() {
            r.push(Diagnostico {
                codigo: CodigoDiagnostico::Sintaxis,
                severidad: Severidad::Error,
                mensaje: "Sobra un paréntesis de cierre".into(),
                ayuda: Some("Este «)» no tiene un «(» que le corresponda.".into()),
                rango: desplazar(t.rango.clone()),
                arreglos: vec![Arreglo { titulo: "Quitar el paréntesis".into(), rango: desplazar(t.rango.clone()), reemplazo: String::new() }],
            });
            sintaxis_ok = false;
        }
    }
    if sintaxis_ok
        && let Some(&k) = abiertos.last()
    {
        let fin = desplazar(texto.len()..texto.len());
        r.push(Diagnostico {
            codigo: CodigoDiagnostico::Sintaxis,
            severidad: Severidad::Error,
            mensaje: "Falta cerrar un paréntesis".into(),
            ayuda: Some("Este «(» no tiene su «)».".into()),
            rango: desplazar(a.t(k).rango.clone()),
            arreglos: vec![Arreglo { titulo: "Cerrar al final".into(), rango: fin, reemplazo: ")".into() }],
        });
        sintaxis_ok = false;
    }

    // 3. Comprobaciones sobre los tokens (funcionan aunque el AST falle).
    peligros(cat, &a, texto, base, r);
    igual_nulo(&a, base, r);
    like_sin_indice(&a, base, r);

    // 4. Análisis completo.
    if !sintaxis_ok {
        return;
    }
    let verbo = verbo_principal(&a);
    let analizada = Parser::parse_sql(d.analizador().as_ref(), texto);
    let sentencias = match analizada {
        Ok(s) => s,
        Err(e) => {
            let mensaje = e.to_string();
            let dml = matches!(verbo.as_str(), "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "WITH" | "VALUES");
            // Una primera palabra desconocida que se parece a una conocida
            // (SELEC, UPDTE…) también se marca; otras órdenes propias de un
            // motor que el analizador no conoce, no.
            let errata = mensaje.contains("Expected: an SQL statement")
                && !PALABRAS_INICIALES.contains(&verbo.as_str())
                && !parecidos(&verbo, PALABRAS_INICIALES).is_empty();
            if dml || errata {
                r.push(error_de_analisis(&a, texto, base, &mensaje));
            }
            return;
        }
    };
    let mapa = MapaPosiciones::new(texto);
    let mut v = Recorrido {
        cat,
        d,
        op,
        mapa,
        base,
        analisis: &a,
        creadas,
        ctes: Vec::new(),
        con_catalogo: !cat.tablas.is_empty(),
        diags: Vec::new(),
    };
    for s in &sentencias {
        v.sentencia(s);
    }
    r.extend(v.diags);
}

/// Palabras con las que empiezan las sentencias habituales.
const PALABRAS_INICIALES: &[&str] = &[
    "SELECT", "INSERT", "UPDATE", "DELETE", "WITH", "CREATE", "ALTER", "DROP", "VALUES", "MERGE", "REPLACE",
    "TRUNCATE", "EXPLAIN", "BEGIN", "COMMIT", "ROLLBACK", "GRANT", "REVOKE", "SHOW", "DESCRIBE", "PRAGMA", "VACUUM",
    "ANALYZE", "SET", "USE", "CALL", "EXEC", "EXECUTE", "DECLARE", "PRINT", "COPY", "LOCK", "UNLOCK", "START",
    "SAVEPOINT", "RELEASE", "COMMENT", "RENAME", "OPTIMIZE", "REINDEX", "ATTACH", "DETACH", "DO", "IF", "WHILE",
];

/// Verbo de la sentencia: la primera palabra o, tras un WITH, la del
/// cuerpo principal.
fn verbo_principal(a: &Analisis) -> String {
    let primera = a.primera();
    if primera != "WITH" {
        return primera;
    }
    for k in 1..a.sig.len() {
        if a.prof[k] == 0 {
            for v in ["SELECT", "INSERT", "UPDATE", "DELETE", "MERGE"] {
                if a.es(k, v) {
                    return v.to_string();
                }
            }
        }
    }
    primera
}

fn primera_mayuscula(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(p) => p.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// Filas aproximadas en forma corta: 1.200, 35.000, 2,5 M.
pub(crate) fn filas_cortas(n: u64) -> String {
    if n >= 1_000_000 {
        let m = n as f64 / 1_000_000.0;
        let s = if m >= 100.0 { format!("{m:.0}") } else { format!("{m:.1}").replace('.', ",") };
        format!("{} M", s.trim_end_matches(",0"))
    } else {
        miles(n)
    }
}

/// Error de `sqlparser` traducido.
fn error_de_analisis(a: &Analisis, texto: &str, base: usize, mensaje: &str) -> Diagnostico {
    let m = mensaje.trim_start_matches("sql parser error: ");
    // «… at Line: 1, Column: 5»
    let (cuerpo, pos) = match m.rfind(" at Line: ") {
        Some(i) => {
            let resto = &m[i + 10..];
            let mut it = resto.split(", Column: ");
            let l = it.next().and_then(|x| x.trim().parse::<u64>().ok());
            let c = it.next().and_then(|x| x.trim().parse::<u64>().ok());
            (&m[..i], l.zip(c))
        }
        None => (m, None),
    };
    let mapa = MapaPosiciones::new(texto);
    let byte = pos.map(|(l, c)| mapa.byte(l, c)).unwrap_or(texto.len());
    // Token en esa posición.
    let token = a.toks.iter().find(|t| t.rango.start <= byte && byte < t.rango.end && !t.es_relleno());
    let rango = match token {
        Some(t) => t.rango.clone(),
        None => {
            let ultimo = a.sig.last().map(|&i| a.toks[i].rango.clone()).unwrap_or(0..texto.len());
            ultimo
        }
    };
    // sqlparser escribe casi siempre «Expected: X, found: Y», pero algunos
    // mensajes van sin los dos puntos («Expected an expression, found: …»).
    let (esperado, encontrado) = match cuerpo.strip_prefix("Expected: ").or_else(|| cuerpo.strip_prefix("Expected ")) {
        Some(x) => match x.rsplit_once(", found: ") {
            Some((e, f)) => (Some(e.to_string()), Some(f.to_string())),
            None => (Some(x.to_string()), None),
        },
        None => (None, None),
    };
    let traducir = |e: &str| -> String {
        let e = e.trim();
        match e {
            "an SQL statement" => "una sentencia SQL".into(),
            "an expression" | "an expression:" => "una expresión".into(),
            "identifier" | "an identifier" => "un nombre".into(),
            "end of statement" => "el final de la sentencia".into(),
            "a value" => "un valor".into(),
            "a data type name" => "un tipo de datos".into(),
            "joined table" => "una tabla".into(),
            "a list of columns in parentheses" => "una lista de columnas entre paréntesis".into(),
            otro => format!("«{otro}»"),
        }
    };
    let mut arreglos = Vec::new();
    let mensaje = match (&esperado, &encontrado) {
        (Some(e), Some(f)) if f == "EOF" => {
            format!("La sentencia está incompleta: falta {}", traducir(e))
        }
        (Some(e), Some(f)) if e == "an SQL statement" => {
            if let Some(p) = parecidos(f, PALABRAS_INICIALES).first() {
                arreglos.push(Arreglo { titulo: format!("Cambiar por {p}"), rango: rango.start + base..rango.end + base, reemplazo: p.clone() });
            }
            format!("«{f}» no es el principio de ninguna sentencia")
        }
        (Some(e), Some(f)) => format!("Se esperaba {} y se encontró «{f}»", traducir(e)),
        (Some(e), None) => format!("Se esperaba {}", traducir(e)),
        _ => format!("Error de sintaxis: {cuerpo}"),
    };
    Diagnostico {
        codigo: CodigoDiagnostico::Sintaxis,
        severidad: Severidad::Error,
        mensaje,
        ayuda: Some(format!("Mensaje del analizador: {cuerpo}")),
        rango: rango.start + base..rango.end + base,
        arreglos,
    }
}

/// UPDATE y DELETE sin WHERE, TRUNCATE, DROP y ALTER … DROP COLUMN.
fn peligros(cat: &Catalogo, a: &Analisis, texto: &str, base: usize, r: &mut Vec<Diagnostico>) {
    let d = cat.dialecto;
    let verbo = verbo_principal(a);
    let k_verbo = (0..a.sig.len()).find(|&k| a.prof[k] == 0 && a.es(k, &verbo)).unwrap_or(0);
    let desplazar = |x: Rango| x.start + base..x.end + base;
    let nivel0 = |p: &str| (0..a.sig.len()).any(|k| a.prof[k] == 0 && a.ambito_de[k] == 0 && a.es(k, p));
    let filas_de = |t: &TablaTexto| crate::completado::resolver(cat, t).and_then(|x| x.filas_aprox);
    match verbo.as_str() {
        "UPDATE" | "DELETE" => {
            if nivel0("WHERE") || nivel0("JOIN") || nivel0("LIMIT") || nivel0("TOP") || nivel0("CURRENT") {
                return;
            }
            // `DELETE t FROM t JOIN …` ya está cubierto; con DELETE … USING
            // sin WHERE se borran todas las filas que casan con la otra
            // tabla: también avisa.
            let objetivo = a.tablas.iter().find(|t| t.introductor >= k_verbo && t.ambito == 0);
            let nombre = objetivo.map(|t| t.nombre().to_string()).unwrap_or_else(|| "la tabla".into());
            let filas = objetivo.and_then(filas_de);
            let (codigo, mensaje) = if verbo == "UPDATE" {
                let cuantas = match filas {
                    Some(n) => format!("las ~{} filas", filas_cortas(n)),
                    None => "todas las filas".into(),
                };
                (CodigoDiagnostico::UpdateSinWhere, format!("UPDATE sin WHERE: cambiará {cuantas} de {nombre}"))
            } else {
                let cuantas = match filas {
                    Some(n) => format!("las ~{} filas", filas_cortas(n)),
                    None => "todas las filas".into(),
                };
                (CodigoDiagnostico::DeleteSinWhere, format!("DELETE sin WHERE: borrará {cuantas} de {nombre}"))
            };
            let fin_rango = objetivo.map(|t| t.rango.end).unwrap_or(a.t(k_verbo).rango.end);
            // El WHERE va antes de RETURNING, OUTPUT, ORDER BY, LIMIT u OPTION.
            let cl = a.clausulas(0);
            let punto = cl
                .iter()
                .find(|(c, k)| *k > k_verbo && matches!(c.as_str(), "RETURNING" | "ORDER" | "LIMIT" | "OPTION") || (c == "OUTPUT" && verbo == "DELETE" && false))
                .map(|(_, k)| a.t(*k).rango.start);
            let arreglo = match punto {
                Some(p) => Arreglo { titulo: "Añadir WHERE".into(), rango: desplazar(p..p), reemplazo: "WHERE  ".into() },
                None => Arreglo { titulo: "Añadir WHERE".into(), rango: desplazar(texto.len()..texto.len()), reemplazo: " WHERE ".into() },
            };
            r.push(Diagnostico {
                codigo,
                severidad: Severidad::Peligro,
                mensaje,
                ayuda: Some(
                    "Sin WHERE la sentencia afecta a toda la tabla. Si es lo que quiere, confírmelo al ejecutar; si no, \
                     añada la condición que elige las filas."
                        .into(),
                ),
                rango: desplazar(a.t(k_verbo).rango.start..fin_rango),
                arreglos: vec![arreglo],
            });
        }
        "TRUNCATE" => {
            let t = a.tablas.first();
            let nombre = t.map(|t| t.nombre().to_string()).unwrap_or_else(|| "la tabla".into());
            let filas = t.and_then(filas_de).map(|n| format!(" (~{} filas)", filas_cortas(n))).unwrap_or_default();
            let deshacer = if d.ddl_transaccional() { "" } else { " y no se puede deshacer" };
            r.push(Diagnostico {
                codigo: CodigoDiagnostico::Destructiva,
                severidad: Severidad::Peligro,
                mensaje: format!("TRUNCATE vacía {nombre}{filas}{deshacer}"),
                ayuda: Some("Borra todas las filas de golpe, sin disparadores de borrado.".into()),
                rango: desplazar(a.t(0).rango.start..t.map(|x| x.rango.end).unwrap_or(a.t(0).rango.end)),
                arreglos: Vec::new(),
            });
        }
        "DROP" => {
            let mut k = 1;
            while a.es(k, "TEMPORARY") || a.es(k, "TEMP") {
                k += 1;
            }
            let objeto = if k < a.sig.len() { a.t(k).valor.to_ascii_uppercase() } else { String::new() };
            let grave = matches!(objeto.as_str(), "TABLE" | "SCHEMA" | "DATABASE");
            let nombre = a
                .tablas
                .first()
                .map(|t| t.nombre().to_string())
                .or_else(|| (k + 1..a.sig.len()).map(|j| a.t(j)).find(|t| t.es_palabra() && !t.es("IF") && !t.es("EXISTS")).map(|t| t.valor.clone()))
                .unwrap_or_default();
            let mensaje = match objeto.as_str() {
                "TABLE" => {
                    let filas = a.tablas.first().and_then(filas_de).map(|n| format!(" y sus ~{} filas", filas_cortas(n))).unwrap_or_else(|| " y todos sus datos".into());
                    format!("DROP TABLE borra la tabla {nombre}{filas}")
                }
                "SCHEMA" => format!("DROP SCHEMA borra el esquema {nombre} con lo que contenga"),
                "DATABASE" => format!("DROP DATABASE borra la base de datos {nombre} entera"),
                "VIEW" | "MATERIALIZED" => format!("DROP VIEW borra la vista {nombre} (las tablas no se tocan)"),
                "INDEX" => format!("DROP INDEX borra el índice {nombre} (los datos no se tocan)"),
                otro => format!("DROP {otro} borra {nombre}"),
            };
            r.push(Diagnostico {
                codigo: CodigoDiagnostico::Destructiva,
                severidad: if grave { Severidad::Peligro } else { Severidad::Aviso },
                mensaje,
                ayuda: Some(if d.ddl_transaccional() {
                    "Dentro de una transacción todavía se puede deshacer con ROLLBACK.".into()
                } else {
                    "En este motor el DDL no es transaccional: no se puede deshacer.".into()
                }),
                rango: desplazar(a.t(0).rango.start..a.t(k.min(a.sig.len() - 1)).rango.end),
                arreglos: Vec::new(),
            });
        }
        "ALTER" => {
            for k in 0..a.sig.len() {
                if a.prof[k] != 0 || !a.es(k, "DROP") {
                    continue;
                }
                let sig = if k + 1 < a.sig.len() { Some(a.t(k + 1)) } else { None };
                let columna = match sig {
                    Some(s) if s.es("COLUMN") => true,
                    Some(s) => {
                        matches!(d, Dialecto::MySql | Dialecto::MariaDb)
                            && s.es_palabra()
                            && !["CONSTRAINT", "INDEX", "KEY", "PRIMARY", "FOREIGN", "CHECK", "PARTITION", "DEFAULT", "NOT"]
                                .iter()
                                .any(|p| s.es(p))
                    }
                    None => false,
                };
                if columna {
                    let fin = a.t((k + 2).min(a.sig.len() - 1)).rango.end;
                    r.push(Diagnostico {
                        codigo: CodigoDiagnostico::Destructiva,
                        severidad: Severidad::Peligro,
                        mensaje: "Quitar una columna borra sus datos".into(),
                        ayuda: Some("Los valores de la columna se pierden en todas las filas.".into()),
                        rango: desplazar(a.t(k).rango.start..fin),
                        arreglos: Vec::new(),
                    });
                }
            }
        }
        _ => {}
    }
}

/// Cláusula (palabra en mayúsculas) a la que pertenece el token `k`,
/// buscando hacia atrás al mismo nivel de paréntesis.
fn clausula_de(a: &Analisis, k: usize) -> String {
    let mut nivel = 0i32;
    for j in (0..k).rev() {
        let t = a.t(j);
        if t.es_signo(")") {
            nivel += 1;
        } else if t.es_signo("(") {
            if nivel == 0 {
                return "(".into();
            }
            nivel -= 1;
        } else if nivel == 0 {
            for c in ["SET", "WHERE", "ON", "HAVING", "SELECT", "WHEN", "VALUES", "CHECK", "UPDATE", "DECLARE"] {
                if t.es(c) {
                    return c.into();
                }
            }
        }
    }
    String::new()
}

/// `= NULL` o `<> NULL` en una comparación (no en una asignación).
fn igual_nulo(a: &Analisis, base: usize, r: &mut Vec<Diagnostico>) {
    let primera = a.primera();
    if primera == "SET" || primera == "DECLARE" {
        return;
    }
    for k in 1..a.sig.len().saturating_sub(1) {
        let t = a.t(k);
        let distinto = t.es_signo("<>") || t.es_signo("!=");
        if !(t.es_signo("=") || distinto) || !a.t(k + 1).es("NULL") {
            continue;
        }
        let izq = a.t(k - 1);
        if izq.clase == ClaseToken::Parametro || izq.texto.starts_with('@') {
            continue;
        }
        let mut cl = clausula_de(a, k);
        if cl == "(" {
            // Dentro de paréntesis: mira la cláusula de fuera (SET (a, b) = …).
            let abre = (0..k).rev().find(|&j| a.prof[j] < a.prof[k] && a.t(j).es_signo("("));
            cl = abre.map(|j| clausula_de(a, j)).unwrap_or_default();
        }
        if matches!(cl.as_str(), "SET" | "UPDATE" | "DECLARE") {
            continue;
        }
        let rango = t.rango.start + base..a.t(k + 1).rango.end + base;
        let (bien, mal) = if distinto { ("IS NOT NULL", t.texto.as_str()) } else { ("IS NULL", "=") };
        r.push(Diagnostico {
            codigo: CodigoDiagnostico::IgualNulo,
            severidad: Severidad::Aviso,
            mensaje: format!("{mal} NULL nunca es cierto; use {bien}"),
            ayuda: Some("Cualquier comparación con NULL da NULL (ni verdadero ni falso), así que no elige ninguna fila.".into()),
            rango: rango.clone(),
            arreglos: vec![Arreglo { titulo: format!("Cambiar por {bien}"), rango, reemplazo: bien.into() }],
        });
    }
}

/// `LIKE '%…'`: el comodín delante impide usar índices.
fn like_sin_indice(a: &Analisis, base: usize, r: &mut Vec<Diagnostico>) {
    for k in 0..a.sig.len().saturating_sub(1) {
        let t = a.t(k);
        if !(t.es("LIKE") || t.es("ILIKE")) {
            continue;
        }
        let p = a.t(k + 1);
        if p.clase == ClaseToken::Texto && (p.valor.starts_with('%') || p.valor.starts_with('_')) && p.valor.len() > 1 {
            r.push(Diagnostico {
                codigo: CodigoDiagnostico::LikeSinIndice,
                severidad: Severidad::Consejo,
                mensaje: format!("{} '{}' no puede usar índices", t.valor.to_uppercase(), p.valor),
                ayuda: Some(
                    "Con un comodín al principio el servidor tiene que mirar todas las filas. En tablas grandes \
                     conviene buscar por el principio del texto o usar búsqueda de texto completo."
                        .into(),
                ),
                rango: t.rango.start + base..p.rango.end + base,
                arreglos: Vec::new(),
            });
        }
    }
}

/// Funciones cuyo primer argumento es una unidad (`day`, `month`…) que el
/// analizador toma por un identificador.
const PRIMERO_ES_UNIDAD: &[&str] =
    &["DATEADD", "DATEDIFF", "DATEDIFF_BIG", "DATEPART", "DATENAME", "DATETRUNC", "DATE_BUCKET", "TIMESTAMPDIFF", "TIMESTAMPADD"];

/// Palabras que el analizador puede dar como identificadores y no son
/// columnas.
const NO_COLUMNAS: &[&str] = &[
    "CURRENT_DATE", "CURRENT_TIME", "CURRENT_TIMESTAMP", "CURRENT_USER", "SESSION_USER", "USER", "LOCALTIME",
    "LOCALTIMESTAMP", "SYSDATE", "SYSTEM_USER", "NULL", "TRUE", "FALSE", "DEFAULT", "ROWID", "OID", "_ROWID_",
    "ROWNUM", "EXCLUDED", "NEW", "OLD", "CTID", "XMIN", "XMAX", "CMIN", "CMAX", "TABLEOID", "INSERTED", "DELETED",
    "CURRENT_SCHEMA", "CURRENT_CATALOG", "UNKNOWN",
];

/// Funciones de agregado (con OVER son de ventana).
const AGREGADOS: &[&str] = &[
    "COUNT", "SUM", "AVG", "MIN", "MAX", "GROUP_CONCAT", "STRING_AGG", "ARRAY_AGG", "JSON_AGG", "JSONB_AGG",
    "JSON_OBJECT_AGG", "JSONB_OBJECT_AGG", "BOOL_AND", "BOOL_OR", "EVERY", "STDDEV", "STDDEV_POP", "STDDEV_SAMP",
    "VARIANCE", "VAR_POP", "VAR_SAMP", "LISTAGG", "JSON_ARRAYAGG", "JSON_OBJECTAGG", "BIT_AND", "BIT_OR", "BIT_XOR",
    "COUNT_BIG", "STDEV", "STDEVP", "VAR", "VARP", "CHECKSUM_AGG", "GROUPING", "PERCENTILE_CONT", "PERCENTILE_DISC",
    "MODE", "TOTAL", "JSON_GROUP_ARRAY", "JSON_GROUP_OBJECT", "APPROX_COUNT_DISTINCT", "ANY_VALUE", "XMLAGG",
];

fn es_agregado(f: &Function) -> bool {
    f.over.is_none() && AGREGADOS.iter().any(|a| nombre_funcion(f).eq_ignore_ascii_case(a))
}

fn nombre_funcion(f: &Function) -> String {
    f.name.0.last().and_then(|p| p.as_ident()).map(|i| i.value.clone()).unwrap_or_default()
}

fn partes(o: &ObjectName) -> Vec<&Ident> {
    o.0.iter().filter_map(|p| p.as_ident()).collect()
}

/// Origen de filas de un SELECT.
#[derive(Clone)]
struct Fuente<'c> {
    /// Nombre con el que se la nombra (alias o nombre).
    visible: String,
    nombre: String,
    tabla: Option<&'c TablaCat>,
    rango: Option<Rango>,
}

/// Ámbito de nombres de un SELECT.
#[derive(Clone, Default)]
struct AmbitoV<'c> {
    fuentes: Vec<Fuente<'c>>,
    /// Hay orígenes cuyas columnas no se conocen (subconsultas, CTE,
    /// funciones de tabla, tablas fuera del catálogo).
    abierto: bool,
    /// Hay uniones con USING o NATURAL (las columnas comunes no son ambiguas).
    usa_using: bool,
    /// Alias de las columnas de salida (válidos en ORDER BY, GROUP BY…).
    alias_salida: Vec<String>,
}

impl<'c> AmbitoV<'c> {
    fn fuente(&self, nombre: &str) -> Option<&Fuente<'c>> {
        self.fuentes
            .iter()
            .find(|f| f.visible.eq_ignore_ascii_case(nombre))
            .or_else(|| self.fuentes.iter().find(|f| f.nombre.eq_ignore_ascii_case(nombre)))
    }
}

/// Columna referenciada en una expresión.
struct RefCol<'e> {
    calificador: Option<&'e Ident>,
    nombre: &'e Ident,
}

struct Recorrido<'a> {
    cat: &'a Catalogo,
    d: Dialecto,
    op: &'a OpcionesValidacion,
    mapa: MapaPosiciones<'a>,
    base: usize,
    analisis: &'a Analisis,
    creadas: &'a [String],
    ctes: Vec<String>,
    con_catalogo: bool,
    diags: Vec<Diagnostico>,
}

impl<'a> Recorrido<'a> {
    fn rango(&self, span: Span) -> Option<Rango> {
        self.mapa.rango(span).map(|r| r.start + self.base..r.end + self.base)
    }

    fn sentencia(&mut self, s: &Statement) {
        match s {
            Statement::Query(q) => self.consulta(q, &[], true, false),
            Statement::Insert(i) => {
                let mut amb = AmbitoV::default();
                if let TableObject::TableName(n) = &i.table {
                    self.registrar_tabla(n, None, &mut amb);
                }
                if let Some(Fuente { tabla: Some(t), nombre, .. }) = amb.fuentes.first().cloned() {
                    for c in &i.columns {
                        if let Some(id) = partes(c).last()
                            && t.columna(&id.value).is_none()
                        {
                            self.columna_inexistente(id, &[t], &nombre);
                        }
                    }
                }
                if let Some(src) = &i.source {
                    self.consulta(src, &[], false, false);
                }
            }
            Statement::Update(u) => {
                let mut amb = AmbitoV::default();
                self.registrar_tablas(std::slice::from_ref(&u.table), &[], &mut amb);
                if let Some(UpdateTableFromKind::AfterSet(v) | UpdateTableFromKind::BeforeSet(v)) = &u.from {
                    self.registrar_tablas(v, &[], &mut amb);
                }
                let pila = vec![amb];
                self.condiciones_union(std::slice::from_ref(&u.table), &pila);
                for asig in &u.assignments {
                    let objetivos: Vec<&ObjectName> = match &asig.target {
                        AssignmentTarget::ColumnName(n) => vec![n],
                        AssignmentTarget::Tuple(v) => v.iter().collect(),
                    };
                    for o in objetivos {
                        let p = partes(o);
                        if let Some(id) = p.last() {
                            let calif = if p.len() >= 2 { Some(p[p.len() - 2]) } else { None };
                            self.comprobar_columna(&RefCol { calificador: calif, nombre: id }, &pila);
                        }
                    }
                    self.expresion(&asig.value, &pila);
                }
                if let Some(w) = &u.selection {
                    self.expresion(w, &pila);
                }
            }
            Statement::Delete(dl) => {
                let mut amb = AmbitoV::default();
                let tablas = match &dl.from {
                    FromTable::WithFromKeyword(v) | FromTable::WithoutKeyword(v) => v,
                };
                self.registrar_tablas(tablas, &[], &mut amb);
                if let Some(u) = &dl.using {
                    self.registrar_tablas(u, &[], &mut amb);
                }
                let pila = vec![amb];
                self.condiciones_union(tablas, &pila);
                if let Some(w) = &dl.selection {
                    self.expresion(w, &pila);
                }
            }
            _ => {}
        }
    }

    /// Recorre una consulta. `raiz`: es la sentencia entera (no una
    /// subconsulta ni el origen de un INSERT). `sub`: es una subconsulta
    /// (para el aviso de ORDER BY innecesario).
    fn consulta(&mut self, q: &Query, padres: &[AmbitoV<'a>], raiz: bool, sub: bool) {
        let n_ctes = self.ctes.len();
        if let Some(w) = &q.with {
            for c in &w.cte_tables {
                self.ctes.push(c.alias.name.value.clone());
                self.consulta(&c.query, padres, false, true);
            }
        }
        let mut limitado = q.limit_clause.is_some() || q.fetch.is_some();
        match q.body.as_ref() {
            SetExpr::Select(s) => {
                limitado |= s.top.is_some();
                self.select(s, padres, raiz, q.order_by.as_ref(), limitado);
            }
            otro => self.conjunto(otro, padres),
        }
        if sub
            && !limitado
            && let Some(ob) = &q.order_by
        {
            self.orden_innecesario(ob);
        }
        self.ctes.truncate(n_ctes);
    }

    fn conjunto(&mut self, se: &SetExpr, padres: &[AmbitoV<'a>]) {
        match se {
            SetExpr::Select(s) => self.select(s, padres, false, None, s.top.is_some()),
            SetExpr::Query(q) => self.consulta(q, padres, false, false),
            SetExpr::SetOperation { left, right, .. } => {
                self.conjunto(left, padres);
                self.conjunto(right, padres);
            }
            SetExpr::Values(v) => {
                let pila: Vec<AmbitoV<'a>> = padres.to_vec();
                for fila in &v.rows {
                    for e in &fila.content {
                        self.expresion(e, &pila);
                    }
                }
            }
            SetExpr::Insert(s) | SetExpr::Update(s) | SetExpr::Delete(s) | SetExpr::Merge(s) => self.sentencia(s),
            SetExpr::Table(_) => {}
        }
    }

    fn orden_innecesario(&mut self, ob: &OrderBy) {
        let a = self.analisis;
        let Some(inicio) = self.mapa.rango(ob.span()).map(|r| r.start) else {
            return;
        };
        // Palabra ORDER que abre la cláusula.
        let Some(k) = (0..a.sig.len()).rev().find(|&k| a.t(k).rango.end <= inicio && a.t(k).es("ORDER")) else {
            return;
        };
        let p = a.prof[k];
        let mut fin = k;
        for j in k + 1..a.sig.len() {
            if a.prof[j] < p || (a.prof[j] == p && a.t(j).es_signo(")")) {
                break;
            }
            if a.prof[j] == p && ["LIMIT", "OFFSET", "FETCH", "FOR", "OPTION", "UNION", "EXCEPT", "INTERSECT"].iter().any(|c| a.t(j).es(c)) {
                break;
            }
            fin = j;
        }
        let rango = a.t(k).rango.start + self.base..a.t(fin).rango.end + self.base;
        let extra = if self.d == Dialecto::SqlServer { " (SQL Server da error si no hay TOP)" } else { "" };
        self.diags.push(Diagnostico {
            codigo: CodigoDiagnostico::OrdenInnecesario,
            severidad: Severidad::Consejo,
            mensaje: format!("ORDER BY en una subconsulta sin LIMIT no sirve{extra}"),
            ayuda: Some("El orden de una subconsulta no se conserva en la consulta de fuera; solo cuesta tiempo.".into()),
            rango: rango.clone(),
            arreglos: vec![Arreglo { titulo: "Quitar ORDER BY".into(), rango, reemplazo: String::new() }],
        });
    }

    /// ¿Hay que avisar si no existe esta tabla?
    fn debe_existir(&self, p: &[&Ident]) -> bool {
        if !self.con_catalogo || p.is_empty() || p.len() > 2 {
            return false;
        }
        let nombre = p[p.len() - 1].value.to_lowercase();
        if nombre.starts_with('#') || nombre.starts_with('@') || nombre.starts_with("pg_") || nombre.starts_with("sqlite_") {
            return false;
        }
        if ["dual", "sysobjects", "syscolumns", "sysindexes"].contains(&nombre.as_str()) || self.creadas.contains(&nombre) {
            return false;
        }
        if p.len() == 2 {
            let e = p[0].value.to_lowercase();
            if ["information_schema", "pg_catalog", "sys", "mysql", "performance_schema", "temp", "pg_temp", "main"]
                .contains(&e.as_str())
            {
                return false;
            }
            // Otra base de datos o un esquema que no está en el catálogo.
            if !self.cat.esquemas.iter().any(|x| x.eq_ignore_ascii_case(&e))
                && !self.cat.tablas.iter().any(|t| t.tabla.esquema.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(&e)))
            {
                return false;
            }
        }
        true
    }

    fn registrar_tabla(&mut self, n: &ObjectName, alias: Option<&TableAlias>, amb: &mut AmbitoV<'a>) {
        let p = partes(n);
        let Some(ultimo) = p.last() else {
            amb.abierto = true;
            return;
        };
        let visible = alias.map(|a| a.name.value.clone()).unwrap_or_else(|| ultimo.value.clone());
        let rango = self.rango(ultimo.span);
        if p.len() == 1 && self.ctes.iter().any(|c| c.eq_ignore_ascii_case(&ultimo.value)) {
            amb.abierto = true;
            amb.fuentes.push(Fuente { visible, nombre: ultimo.value.clone(), tabla: None, rango });
            return;
        }
        let esquema = if p.len() >= 2 { Some(p[p.len() - 2].value.as_str()) } else { None };
        let esquema = if self.d == Dialecto::Sqlite && esquema.is_some_and(|e| e.eq_ignore_ascii_case("main")) { None } else { esquema };
        // `base.esquema.tabla` de otra base: el catálogo no la conoce y sus
        // columnas no se comprueban (ni contra una tabla con el mismo nombre
        // de esta base).
        let base = if p.len() >= 3 { Some(p[p.len() - 3].value.as_str()) } else { None };
        let tabla = self.cat.tabla_en(base, esquema, &ultimo.value);
        if let Some(t) = tabla
            && esquema.is_none()
        {
            self.fuera_de_la_ruta(ultimo, t);
        }
        if tabla.is_none() {
            amb.abierto = true;
            if self.debe_existir(&p) {
                self.tabla_inexistente(ultimo, esquema);
            }
        }
        amb.fuentes.push(Fuente { visible, nombre: ultimo.value.clone(), tabla, rango });
    }

    fn registrar_factor(&mut self, f: &TableFactor, padres: &[AmbitoV<'a>], amb: &mut AmbitoV<'a>) {
        match f {
            TableFactor::Table { name, alias, args, .. } => {
                if args.is_some() {
                    amb.abierto = true;
                    if let Some(a) = alias {
                        amb.fuentes.push(Fuente { visible: a.name.value.clone(), nombre: a.name.value.clone(), tabla: None, rango: None });
                    }
                } else {
                    self.registrar_tabla(name, alias.as_ref(), amb);
                }
            }
            TableFactor::Derived { lateral, subquery, alias, .. } => {
                if *lateral {
                    let mut pila = vec![amb.clone()];
                    pila.extend(padres.iter().cloned());
                    self.consulta(subquery, &pila, false, true);
                } else {
                    self.consulta(subquery, padres, false, true);
                }
                amb.abierto = true;
                if let Some(a) = alias {
                    amb.fuentes.push(Fuente { visible: a.name.value.clone(), nombre: a.name.value.clone(), tabla: None, rango: None });
                }
            }
            TableFactor::NestedJoin { table_with_joins, .. } => {
                self.registrar_tablas(std::slice::from_ref(table_with_joins.as_ref()), padres, amb);
            }
            _ => amb.abierto = true,
        }
    }

    fn registrar_tablas(&mut self, v: &[TableWithJoins], padres: &[AmbitoV<'a>], amb: &mut AmbitoV<'a>) {
        for twj in v {
            self.registrar_factor(&twj.relation, padres, amb);
            for j in &twj.joins {
                self.registrar_factor(&j.relation, padres, amb);
                if let Some(JoinConstraint::Using(_) | JoinConstraint::Natural) = restriccion(&j.join_operator) {
                    amb.usa_using = true;
                }
            }
        }
    }

    fn condiciones_union(&mut self, v: &[TableWithJoins], pila: &[AmbitoV<'a>]) {
        for twj in v {
            for j in &twj.joins {
                if let Some(JoinConstraint::On(e)) = restriccion(&j.join_operator) {
                    self.expresion(e, pila);
                }
            }
        }
    }

    fn select(&mut self, s: &Select, padres: &[AmbitoV<'a>], raiz: bool, orden: Option<&OrderBy>, limitado: bool) {
        let mut amb = AmbitoV::default();
        self.registrar_tablas(&s.from, padres, &mut amb);
        for item in &s.projection {
            if let SelectItem::ExprWithAlias { alias, .. } = item {
                amb.alias_salida.push(alias.value.clone());
            }
        }
        let mut pila = vec![amb];
        pila.extend(padres.iter().cloned());
        self.condiciones_union(&s.from, &pila);
        for item in &s.projection {
            match item {
                SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => self.expresion(e, &pila),
                SelectItem::ExprWithAliases { expr, .. } => self.expresion(expr, &pila),
                SelectItem::QualifiedWildcard(SelectItemQualifiedWildcardKind::ObjectName(n), _) => {
                    // t.* con un alias que no existe.
                    if let Some(id) = partes(n).last()
                        && self.con_catalogo
                        && !pila[0].abierto
                        && pila[0].fuente(&id.value).is_none()
                        && !pila[0].fuentes.is_empty()
                    {
                        let rango = self.rango(id.span).unwrap_or(self.base..self.base);
                        self.diags.push(Diagnostico {
                            codigo: CodigoDiagnostico::TablaInexistente,
                            severidad: Severidad::Error,
                            mensaje: format!("No hay ninguna tabla ni alias «{}» en el FROM", id.value),
                            ayuda: None,
                            rango,
                            arreglos: Vec::new(),
                        });
                    }
                }
                _ => {}
            }
        }
        if let Some(w) = &s.selection {
            self.expresion(w, &pila);
        }
        if let GroupByExpr::Expressions(v, _) = &s.group_by {
            for e in v {
                self.expresion(e, &pila);
            }
        }
        if let Some(h) = &s.having {
            self.expresion(h, &pila);
        }
        if let Some(OrderBy { kind: OrderByKind::Expressions(v), .. }) = orden {
            for o in v {
                self.expresion(&o.expr, &pila);
            }
        }
        self.producto_cartesiano(s, &pila[0], raiz);
        self.falta_en_group_by(s, &pila[0], raiz);
        if raiz && !limitado {
            self.asterisco_grande(s, &pila[0]);
        }
    }

    fn expresion(&mut self, e: &Expr, pila: &[AmbitoV<'a>]) {
        match e {
            Expr::Identifier(id) => self.comprobar_columna(&RefCol { calificador: None, nombre: id }, pila),
            Expr::CompoundIdentifier(ids) if ids.len() >= 2 => {
                self.comprobar_columna(&RefCol { calificador: Some(&ids[ids.len() - 2]), nombre: &ids[ids.len() - 1] }, pila)
            }
            Expr::Subquery(q) | Expr::Exists { subquery: q, .. } => self.consulta(q, pila, false, true),
            Expr::InSubquery { expr, subquery, negated } => {
                self.expresion(expr, pila);
                self.consulta(subquery, pila, false, true);
                if *negated {
                    self.not_in_con_nulos(e, subquery, pila);
                }
            }
            Expr::Function(f) => {
                let unidad = PRIMERO_ES_UNIDAD.iter().any(|u| nombre_funcion(f).eq_ignore_ascii_case(u));
                match &f.args {
                    FunctionArguments::List(l) => {
                        for (i, arg) in l.args.iter().enumerate() {
                            if unidad && i == 0 {
                                continue;
                            }
                            let x = match arg {
                                FunctionArg::Unnamed(x) | FunctionArg::Named { arg: x, .. } | FunctionArg::ExprNamed { arg: x, .. } => x,
                            };
                            if let FunctionArgExpr::Expr(x) = x {
                                self.expresion(x, pila);
                            }
                        }
                    }
                    FunctionArguments::Subquery(q) => self.consulta(q, pila, false, true),
                    FunctionArguments::None => {}
                }
                if let Some(fl) = &f.filter {
                    self.expresion(fl, pila);
                }
            }
            otro => {
                for h in hijos(otro) {
                    self.expresion(h, pila);
                }
            }
        }
    }

    /// Comprueba que una columna existe y no es ambigua.
    fn comprobar_columna(&mut self, c: &RefCol, pila: &[AmbitoV<'a>]) {
        if !self.con_catalogo {
            return;
        }
        let id = c.nombre;
        let n = id.value.as_str();
        if matches!(id.quote_style, Some('\'')) || n.starts_with(['@', '#', ':', '$', '?']) || n.is_empty() {
            return;
        }
        if self.d == Dialecto::MySql && id.quote_style == Some('"') {
            return;
        }
        match c.calificador {
            None => {
                if id.quote_style.is_none() && NO_COLUMNAS.iter().any(|x| n.eq_ignore_ascii_case(x)) {
                    return;
                }
                for amb in pila {
                    let con: Vec<&Fuente<'a>> =
                        amb.fuentes.iter().filter(|f| f.tabla.is_some_and(|t| t.columna(n).is_some())).collect();
                    if con.len() > 1 && !amb.usa_using {
                        let nombres: Vec<String> = con.iter().map(|f| f.visible.clone()).collect();
                        let rango = self.rango(id.span).unwrap_or(self.base..self.base);
                        let arreglos = nombres
                            .iter()
                            .map(|v| Arreglo {
                                titulo: format!("Usar {v}.{n}"),
                                rango: rango.clone(),
                                reemplazo: format!("{}.{}", self.d.citar_si_hace_falta(v), self.d.citar_si_hace_falta(n)),
                            })
                            .collect();
                        let lista = match nombres.len() {
                            2 => format!("{} y en {}", nombres[0], nombres[1]),
                            _ => nombres.join(", "),
                        };
                        self.diags.push(Diagnostico {
                            codigo: CodigoDiagnostico::ColumnaAmbigua,
                            severidad: Severidad::Error,
                            mensaje: format!("«{n}» está en {lista}: indique cuál"),
                            ayuda: Some("Escriba delante el alias de la tabla (alias.columna).".into()),
                            rango,
                            arreglos,
                        });
                        return;
                    }
                    if !con.is_empty() || amb.abierto || amb.alias_salida.iter().any(|a| a.eq_ignore_ascii_case(n)) {
                        return;
                    }
                }
                let Some(primero) = pila.first() else {
                    return;
                };
                let tablas: Vec<&TablaCat> = primero.fuentes.iter().filter_map(|f| f.tabla).collect();
                if tablas.is_empty() {
                    return;
                }
                let nombre = if primero.fuentes.len() == 1 { primero.fuentes[0].nombre.clone() } else { String::new() };
                self.columna_inexistente(id, &tablas, &nombre);
            }
            Some(q) => {
                for amb in pila {
                    if let Some(f) = amb.fuente(&q.value) {
                        if let Some(t) = f.tabla
                            && t.columna(n).is_none()
                        {
                            let nombre = f.nombre.clone();
                            self.columna_inexistente(id, &[t], &nombre);
                        }
                        return;
                    }
                }
            }
        }
    }

    fn columna_inexistente(&mut self, id: &Ident, tablas: &[&TablaCat], nombre_tabla: &str) {
        let candidatos: Vec<&str> = tablas.iter().flat_map(|t| t.columnas.iter().map(|c| c.nombre.as_str())).collect();
        let parecidas = parecidos(&id.value, &candidatos);
        let rango = self.rango(id.span).unwrap_or(self.base..self.base);
        let donde = if nombre_tabla.is_empty() { String::new() } else { format!(" en {nombre_tabla}") };
        let pregunta = parecidas.first().map(|p| format!(". ¿«{p}»?")).unwrap_or_default();
        let arreglos = parecidas
            .iter()
            .map(|p| Arreglo { titulo: format!("Cambiar por {p}"), rango: rango.clone(), reemplazo: self.d.citar_si_hace_falta(p) })
            .collect();
        self.diags.push(Diagnostico {
            codigo: CodigoDiagnostico::ColumnaInexistente,
            severidad: Severidad::Error,
            mensaje: format!("No existe la columna «{}»{donde}{pregunta}", id.value),
            ayuda: Some("Si la columna es nueva, refresque el catálogo de la conexión.".into()),
            rango,
            arreglos,
        });
    }

    /// Nombre sin calificar de una tabla que solo está en un esquema en el
    /// que el servidor no busca (PostgreSQL fuera del `search_path`, SQL
    /// Server fuera del esquema del usuario y `dbo`, MySQL en otra base):
    /// el servidor no la encontrará.
    fn fuera_de_la_ruta(&mut self, id: &Ident, t: &TablaCat) {
        if !self.con_catalogo || self.d == Dialecto::Sqlite {
            return;
        }
        let ruta = self.cat.ruta();
        let Some(esq) = t.tabla.esquema.as_deref() else { return };
        if ruta.is_empty() || ruta.iter().any(|r| r.eq_ignore_ascii_case(esq)) {
            return;
        }
        let rango = self.rango(id.span).unwrap_or(self.base..self.base);
        let calificado = self.d.calificado(Some(esq), &t.tabla.nombre);
        self.diags.push(Diagnostico {
            codigo: CodigoDiagnostico::TablaInexistente,
            severidad: Severidad::Aviso,
            mensaje: format!("«{}» no está en {} sino en «{esq}»: califique el nombre", id.value, ruta.join(", ")),
            ayuda: Some("Sin el esquema, el servidor busca la tabla solo en su ruta de búsqueda y no la encontrará.".into()),
            rango: rango.clone(),
            arreglos: vec![Arreglo { titulo: format!("Cambiar por {calificado}"), rango, reemplazo: calificado }],
        });
    }

    fn tabla_inexistente(&mut self, id: &Ident, esquema: Option<&str>) {
        let candidatos: Vec<&str> = self
            .cat
            .tablas
            .iter()
            .filter(|t| esquema.is_none() || t.tabla.esquema.as_deref().is_some_and(|e| esquema.is_some_and(|x| x.eq_ignore_ascii_case(e))))
            .map(|t| t.tabla.nombre.as_str())
            .collect();
        let parecidas = parecidos(&id.value, &candidatos);
        let rango = self.rango(id.span).unwrap_or(self.base..self.base);
        let pregunta = parecidas.first().map(|p| format!(". ¿«{p}»?")).unwrap_or_default();
        let arreglos = parecidas
            .iter()
            .map(|p| Arreglo { titulo: format!("Cambiar por {p}"), rango: rango.clone(), reemplazo: self.d.citar_si_hace_falta(p) })
            .collect();
        let donde = esquema.map(|e| format!(" en el esquema {e}")).unwrap_or_default();
        self.diags.push(Diagnostico {
            codigo: CodigoDiagnostico::TablaInexistente,
            severidad: Severidad::Error,
            mensaje: format!("No existe la tabla «{}»{donde}{pregunta}", id.value),
            ayuda: Some("Si la tabla es nueva, refresque el catálogo de la conexión.".into()),
            rango,
            arreglos,
        });
    }

    /// Fuente (índice) y nombre de columna a los que se refiere una
    /// referencia, dentro de un ámbito.
    fn resolver_en(&self, c: &RefCol, amb: &AmbitoV<'a>) -> Option<(usize, String)> {
        match c.calificador {
            Some(q) => {
                let i = amb
                    .fuentes
                    .iter()
                    .position(|f| f.visible.eq_ignore_ascii_case(&q.value))
                    .or_else(|| amb.fuentes.iter().position(|f| f.nombre.eq_ignore_ascii_case(&q.value)))?;
                Some((i, c.nombre.value.to_lowercase()))
            }
            None => {
                let v: Vec<usize> = amb
                    .fuentes
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| f.tabla.is_some_and(|t| t.columna(&c.nombre.value).is_some()))
                    .map(|(i, _)| i)
                    .collect();
                if v.len() == 1 {
                    Some((v[0], c.nombre.value.to_lowercase()))
                } else if v.is_empty() && amb.fuentes.len() == 1 {
                    Some((0, c.nombre.value.to_lowercase()))
                } else {
                    None
                }
            }
        }
    }

    fn producto_cartesiano(&mut self, s: &Select, amb: &AmbitoV<'a>, raiz: bool) {
        // Nodos: cada origen del FROM, en orden; grupos unidos por JOIN … ON.
        let n = amb.fuentes.len();
        if n < 2 {
            return;
        }
        let mut grupo: Vec<usize> = (0..n).collect();
        fn raiz_de(g: &mut [usize], mut i: usize) -> usize {
            while g[i] != i {
                g[i] = g[g[i]];
                i = g[i];
            }
            i
        }
        fn unir(g: &mut [usize], a: usize, b: usize) {
            let (x, y) = (raiz_de(g, a), raiz_de(g, b));
            if x != y {
                g[y] = x;
            }
        }
        // El orden de las fuentes sigue el de registrar_tablas: relación y
        // después cada unión, por cada elemento del FROM.
        let mut i = 0;
        let mut alguna_union_sin_on = false;
        for twj in &s.from {
            let primero = i;
            i += cuenta_fuentes(&twj.relation);
            for j in &twj.joins {
                let k = i;
                i += cuenta_fuentes(&j.relation);
                let sin_on = matches!(j.join_operator, JoinOperator::Join(JoinConstraint::None) | JoinOperator::Inner(JoinConstraint::None));
                if sin_on {
                    alguna_union_sin_on = true;
                } else if k < n {
                    unir(&mut grupo, primero, k);
                }
            }
        }
        if i != n {
            // Orígenes que no se cuentan igual (funciones de tabla sin alias…).
            return;
        }
        let grupos = (0..n).filter(|&x| raiz_de(&mut grupo, x) == x).count();
        if grupos < 2 {
            return;
        }
        // Las condiciones del WHERE unen grupos.
        if let Some(w) = &s.selection {
            if contiene_subconsulta(w) {
                return;
            }
            for conj in conjunciones(w) {
                let mut refs = Vec::new();
                columnas_de_expr(conj, &mut refs, false);
                let mut nodos = Vec::new();
                for c in &refs {
                    match self.resolver_en(c, amb) {
                        Some((f, _)) => nodos.push(f),
                        None => {
                            if c.calificador.is_none() && amb.fuentes.iter().any(|f| f.tabla.is_none()) {
                                return;
                            }
                            if c.calificador.is_some() {
                                // Columna de una consulta exterior.
                                continue;
                            }
                            return;
                        }
                    }
                }
                for par in nodos.windows(2) {
                    unir(&mut grupo, par[0], par[1]);
                }
            }
        }
        let a0 = raiz_de(&mut grupo, 0);
        let Some(b) = (1..n).find(|&x| raiz_de(&mut grupo, x) != a0) else {
            return;
        };
        let fa = &amb.fuentes[0];
        let fb = &amb.fuentes[b];
        let cuantas = match (fa.tabla.and_then(|t| t.filas_aprox), fb.tabla.and_then(|t| t.filas_aprox)) {
            (Some(x), Some(y)) => format!("saldrán {} × {} filas", filas_cortas(x), filas_cortas(y)),
            _ => "se combinará cada fila de una con todas las de la otra".into(),
        };
        let mut arreglos = Vec::new();
        if raiz && !alguna_union_sin_on {
            // Busca una clave foránea entre los dos grupos.
            let grupo_a: Vec<usize> = (0..n).filter(|&x| raiz_de(&mut grupo, x) == a0).collect();
            let gb = raiz_de(&mut grupo, b);
            let grupo_b: Vec<usize> = (0..n).filter(|&x| raiz_de(&mut grupo, x) == gb).collect();
            'fuera: for &x in &grupo_a {
                for &y in &grupo_b {
                    let (Some(tx), Some(ty)) = (amb.fuentes[x].tabla, amb.fuentes[y].tabla) else {
                        continue;
                    };
                    if let Some((origen, f)) = self.cat.foraneas_entre(&tx.tabla, &ty.tabla).into_iter().next() {
                        let (hijo, padre) = if *origen == tx.tabla { (x, y) } else { (y, x) };
                        let h = self.d.citar_si_hace_falta(&amb.fuentes[hijo].visible);
                        let p = self.d.citar_si_hace_falta(&amb.fuentes[padre].visible);
                        let cond = f
                            .columnas
                            .iter()
                            .zip(&f.columnas_destino)
                            .map(|(c, cd)| format!("{h}.{} = {p}.{}", self.d.citar_si_hace_falta(c), self.d.citar_si_hace_falta(cd)))
                            .collect::<Vec<_>>()
                            .join(" AND ");
                        let titulo = format!("Unir por {}.{}", amb.fuentes[hijo].visible, f.columnas.join(", "));
                        if let Some(a) = self.insertar_condicion(&cond) {
                            arreglos.push(Arreglo { titulo, rango: a.0, reemplazo: a.1 });
                        }
                        break 'fuera;
                    }
                }
            }
        }
        let rango = fb.rango.clone().unwrap_or(self.base..self.base);
        self.diags.push(Diagnostico {
            codigo: CodigoDiagnostico::ProductoCartesiano,
            severidad: Severidad::Aviso,
            mensaje: format!("{} y {} no están unidas: {cuantas}", fa.visible, fb.visible),
            ayuda: Some("Añada la condición que relaciona las dos tablas (en un JOIN … ON o en el WHERE).".into()),
            rango,
            arreglos,
        });
    }

    /// Dónde y qué insertar para añadir una condición al WHERE de la
    /// sentencia (ámbito raíz).
    fn insertar_condicion(&self, cond: &str) -> Option<(Rango, String)> {
        let a = self.analisis;
        let cl = a.clausulas(0);
        let fin_de = ["GROUP", "HAVING", "ORDER", "LIMIT", "OFFSET", "FETCH", "UNION", "EXCEPT", "INTERSECT", "WINDOW", "FOR", "OPTION"];
        if let Some((_, k)) = cl.iter().find(|(c, _)| c == "WHERE") {
            let fin = a.fin_de_clausula(0, *k, &fin_de);
            return Some((fin + self.base..fin + self.base, format!(" AND {cond}")));
        }
        let (_, k) = cl.iter().find(|(c, _)| c == "FROM")?;
        let mut fin_from = fin_de.to_vec();
        fin_from.push("WHERE");
        let fin = a.fin_de_clausula(0, *k, &fin_from);
        Some((fin + self.base..fin + self.base, format!(" WHERE {cond}")))
    }

    fn falta_en_group_by(&mut self, s: &Select, amb: &AmbitoV<'a>, raiz: bool) {
        let grupo: Vec<&Expr> = match &s.group_by {
            GroupByExpr::Expressions(v, _) => {
                let mut r = Vec::new();
                for e in v {
                    match e {
                        Expr::Rollup(l) | Expr::Cube(l) | Expr::GroupingSets(l) => r.extend(l.iter().flatten()),
                        otro => r.push(otro),
                    }
                }
                r
            }
            GroupByExpr::All(_) => return,
        };
        let exprs_salida: Vec<(&Expr, Option<&Ident>)> = s
            .projection
            .iter()
            .filter_map(|i| match i {
                SelectItem::UnnamedExpr(e) => Some((e, None)),
                SelectItem::ExprWithAlias { expr, alias } => Some((expr, Some(alias))),
                _ => None,
            })
            .collect();
        let hay_agregados = exprs_salida.iter().any(|(e, _)| contiene_agregado(e))
            || s.having.as_ref().is_some_and(contiene_agregado);
        if grupo.is_empty() && !hay_agregados {
            return;
        }
        if grupo.is_empty() && s.projection.iter().any(|i| matches!(i, SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..))) {
            return;
        }
        // Lo agrupado: textos normalizados y columnas resueltas.
        let mut textos: Vec<String> = Vec::new();
        let mut columnas: Vec<(usize, String)> = Vec::new();
        for g in &grupo {
            let g: &Expr = match g {
                Expr::Value(v) => {
                    // GROUP BY 2
                    if let Value::Number(n, _) = &v.value
                        && let Ok(i) = n.parse::<usize>()
                        && let Some((e, _)) = s.projection.get(i.wrapping_sub(1)).and_then(|it| match it {
                            SelectItem::UnnamedExpr(e) => Some((e, ())),
                            SelectItem::ExprWithAlias { expr, .. } => Some((expr, ())),
                            _ => None,
                        })
                    {
                        e
                    } else {
                        g
                    }
                }
                Expr::Identifier(id) => {
                    // GROUP BY alias
                    exprs_salida
                        .iter()
                        .find(|(_, a)| a.is_some_and(|a| a.value.eq_ignore_ascii_case(&id.value)))
                        .map(|(e, _)| *e)
                        .unwrap_or(g)
                }
                _ => g,
            };
            textos.push(normalizar(g));
            let mut refs = Vec::new();
            columnas_de_expr(g, &mut refs, false);
            if let [c] = refs.as_slice()
                && let Some(r) = self.resolver_en(c, amb)
            {
                columnas.push(r);
            }
        }
        let severidad = match self.d {
            Dialecto::Postgres | Dialecto::SqlServer | Dialecto::MySql => Severidad::Error,
            Dialecto::MariaDb | Dialecto::Sqlite => Severidad::Aviso,
        };
        let mut faltan: Vec<(String, Option<Rango>)> = Vec::new();
        for (e, _) in &exprs_salida {
            if textos.contains(&normalizar(e)) {
                continue;
            }
            let mut refs = Vec::new();
            columnas_de_expr(e, &mut refs, true);
            for c in &refs {
                let texto = match c.calificador {
                    Some(q) => format!("{}.{}", q.value, c.nombre.value),
                    None => c.nombre.value.clone(),
                };
                if textos.contains(&texto.to_lowercase()) {
                    continue;
                }
                if let Some((f, col)) = self.resolver_en(c, amb) {
                    if columnas.contains(&(f, col.clone())) {
                        continue;
                    }
                    // Dependencia funcional: se agrupa por la clave primaria.
                    if let Some(t) = amb.fuentes[f].tabla {
                        let pk = t.clave_primaria();
                        if !pk.is_empty() && pk.iter().all(|p| columnas.contains(&(f, p.to_lowercase()))) {
                            continue;
                        }
                    }
                } else if c.calificador.is_some() {
                    // Columna de una consulta exterior o de origen desconocido.
                    continue;
                } else if !amb.fuentes.iter().all(|f| f.tabla.is_some()) {
                    continue;
                }
                if !faltan.iter().any(|(t, _)| t.eq_ignore_ascii_case(&texto)) {
                    faltan.push((texto, self.rango(c.nombre.span)));
                }
            }
        }
        for (texto, rango) in faltan {
            let mensaje = if grupo.is_empty() {
                format!("{texto} no está agregada y no hay GROUP BY")
            } else {
                format!("{texto} no está en GROUP BY ni agregada")
            };
            let mut arreglos = Vec::new();
            if raiz {
                let a = self.analisis;
                let cl = a.clausulas(0);
                let fin_de = ["HAVING", "ORDER", "LIMIT", "OFFSET", "FETCH", "UNION", "EXCEPT", "INTERSECT", "WINDOW", "FOR", "OPTION"];
                if let Some((_, k)) = cl.iter().find(|(c, _)| c == "GROUP") {
                    let fin = a.fin_de_clausula(0, *k, &fin_de) + self.base;
                    arreglos.push(Arreglo { titulo: format!("Añadir {texto} al GROUP BY"), rango: fin..fin, reemplazo: format!(", {texto}") });
                } else if let Some((_, k)) = cl.iter().rev().find(|(c, _)| c == "WHERE" || c == "FROM") {
                    let mut fin_g = fin_de.to_vec();
                    fin_g.extend(["WHERE", "GROUP"]);
                    let fin = a.fin_de_clausula(0, *k, &fin_g) + self.base;
                    arreglos.push(Arreglo { titulo: format!("Agrupar por {texto}"), rango: fin..fin, reemplazo: format!(" GROUP BY {texto}") });
                }
            }
            self.diags.push(Diagnostico {
                codigo: CodigoDiagnostico::FaltaEnGroupBy,
                severidad,
                mensaje,
                ayuda: Some(
                    "En una consulta con agregados (COUNT, SUM…) cada columna de la salida tiene que estar en GROUP BY o \
                     dentro de un agregado."
                        .into(),
                ),
                rango: rango.unwrap_or(self.base..self.base),
                arreglos,
            });
        }
    }

    fn asterisco_grande(&mut self, s: &Select, amb: &AmbitoV<'a>) {
        if !self.con_catalogo || s.selection.is_some() || !matches!(&s.group_by, GroupByExpr::Expressions(v, _) if v.is_empty()) {
            return;
        }
        let asterisco = s.projection.iter().any(|i| matches!(i, SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)));
        if !asterisco || s.projection.iter().any(|i| matches!(i, SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } if contiene_agregado(e))) {
            return;
        }
        let Some((f, filas)) = amb
            .fuentes
            .iter()
            .filter_map(|f| f.tabla.and_then(|t| t.filas_aprox).map(|n| (f, n)))
            .max_by_key(|(_, n)| *n)
        else {
            return;
        };
        if filas < self.op.filas_tabla_grande {
            return;
        }
        let a = self.analisis;
        let k_select = (0..a.sig.len()).find(|&k| a.prof[k] == 0 && a.es(k, "SELECT"));
        let rango_select = k_select.map(|k| a.t(k).rango.clone()).unwrap_or(0..0);
        let arreglo = match self.d.forma_limite() {
            FormaLimite::TopOffsetFetch => {
                // Tras SELECT (o SELECT DISTINCT).
                let fin = match k_select {
                    Some(k) if a.es(k + 1, "DISTINCT") => a.t(k + 1).rango.end,
                    _ => rango_select.end,
                } + self.base;
                Arreglo { titulo: "Añadir TOP (1000)".into(), rango: fin..fin, reemplazo: " TOP (1000)".into() }
            }
            FormaLimite::LimitOffset => {
                let fin = a.sig.last().map(|&i| {
                    let t = &a.toks[i];
                    if t.es_signo(";") { t.rango.start } else { t.rango.end }
                }).unwrap_or(0) + self.base;
                Arreglo { titulo: "Añadir LIMIT 1000".into(), rango: fin..fin, reemplazo: " LIMIT 1000".into() }
            }
        };
        self.diags.push(Diagnostico {
            codigo: CodigoDiagnostico::SelectAsteriscoGrande,
            severidad: Severidad::Aviso,
            mensaje: format!("SELECT * sobre {} (~{} filas) sin límite", f.nombre, filas_cortas(filas)),
            ayuda: Some("Traerá todas las filas y todas las columnas. Limite las filas o elija las columnas que necesita.".into()),
            rango: rango_select.start + self.base..rango_select.end + self.base,
            arreglos: vec![arreglo],
        });
    }

    fn not_in_con_nulos(&mut self, e: &Expr, sub: &Query, padres: &[AmbitoV<'a>]) {
        let SetExpr::Select(s) = sub.body.as_ref() else {
            return;
        };
        let [SelectItem::UnnamedExpr(x) | SelectItem::ExprWithAlias { expr: x, .. }] = s.projection.as_slice() else {
            return;
        };
        let mut refs = Vec::new();
        columnas_de_expr(x, &mut refs, false);
        let [c] = refs.as_slice() else {
            return;
        };
        if !matches!(x, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
            return;
        }
        // Ámbito de la subconsulta sin volver a avisar de nada.
        let mut amb = AmbitoV::default();
        let guardados = std::mem::take(&mut self.diags);
        self.registrar_tablas(&s.from, padres, &mut amb);
        self.diags = guardados;
        let Some((f, col)) = self.resolver_en(c, &amb) else {
            return;
        };
        let Some(t) = amb.fuentes[f].tabla else {
            return;
        };
        let Some(cc) = t.columna(&col) else {
            return;
        };
        if !cc.nulable || cc.en_clave_primaria {
            return;
        }
        let filtra = s.selection.as_ref().is_some_and(|w| {
            let w = w.to_string().to_uppercase();
            w.contains("IS NOT NULL") && w.contains(&col.to_uppercase())
        });
        if filtra {
            return;
        }
        let rango = self.rango(e.span()).unwrap_or(self.base..self.base);
        self.diags.push(Diagnostico {
            codigo: CodigoDiagnostico::NotInConNulos,
            severidad: Severidad::Aviso,
            mensaje: format!("NOT IN con {}.{}, que admite NULL: si hay algún NULL no devolverá nada", t.tabla.nombre, cc.nombre),
            ayuda: Some(format!(
                "Use NOT EXISTS o añada «WHERE {} IS NOT NULL» a la subconsulta.",
                self.d.citar_si_hace_falta(&cc.nombre)
            )),
            rango,
            arreglos: Vec::new(),
        });
    }
}

fn restriccion(o: &JoinOperator) -> Option<&JoinConstraint> {
    match o {
        JoinOperator::Join(c)
        | JoinOperator::Inner(c)
        | JoinOperator::Left(c)
        | JoinOperator::LeftOuter(c)
        | JoinOperator::Right(c)
        | JoinOperator::RightOuter(c)
        | JoinOperator::FullOuter(c)
        | JoinOperator::CrossJoin(c)
        | JoinOperator::Semi(c)
        | JoinOperator::LeftSemi(c)
        | JoinOperator::RightSemi(c)
        | JoinOperator::Anti(c)
        | JoinOperator::LeftAnti(c)
        | JoinOperator::RightAnti(c)
        | JoinOperator::AsOf { constraint: c, .. } => Some(c),
        _ => None,
    }
}

/// Cuántas fuentes registra `registrar_factor` para un origen.
fn cuenta_fuentes(f: &TableFactor) -> usize {
    match f {
        TableFactor::Table { args: Some(_), alias, .. } => usize::from(alias.is_some()),
        TableFactor::Table { .. } => 1,
        TableFactor::Derived { alias, .. } => usize::from(alias.is_some()),
        TableFactor::NestedJoin { table_with_joins, .. } => {
            cuenta_fuentes(&table_with_joins.relation) + table_with_joins.joins.iter().map(|j| cuenta_fuentes(&j.relation)).sum::<usize>()
        }
        _ => 0,
    }
}

/// Subexpresiones directas (sin entrar en subconsultas).
fn hijos(e: &Expr) -> Vec<&Expr> {
    match e {
        Expr::BinaryOp { left, right, .. } | Expr::AnyOp { left, right, .. } | Expr::AllOp { left, right, .. } => {
            vec![left, right]
        }
        Expr::IsDistinctFrom(a, b) | Expr::IsNotDistinctFrom(a, b) => vec![a, b],
        Expr::UnaryOp { expr, .. }
        | Expr::Nested(expr)
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr)
        | Expr::IsTrue(expr)
        | Expr::IsNotTrue(expr)
        | Expr::IsFalse(expr)
        | Expr::IsNotFalse(expr)
        | Expr::IsUnknown(expr)
        | Expr::IsNotUnknown(expr)
        | Expr::Cast { expr, .. }
        | Expr::Convert { expr, .. }
        | Expr::Extract { expr, .. }
        | Expr::Ceil { expr, .. }
        | Expr::Floor { expr, .. }
        | Expr::Collate { expr, .. } => vec![expr],
        Expr::InList { expr, list, .. } => {
            let mut v: Vec<&Expr> = vec![expr];
            v.extend(list.iter());
            v
        }
        Expr::Between { expr, low, high, .. } => vec![expr, low, high],
        Expr::Like { expr, pattern, .. } | Expr::ILike { expr, pattern, .. } | Expr::SimilarTo { expr, pattern, .. } => {
            vec![expr, pattern]
        }
        Expr::RLike { expr, pattern, .. } => vec![expr, pattern],
        Expr::AtTimeZone { timestamp, time_zone } => vec![timestamp, time_zone],
        Expr::Position { expr, r#in } => vec![expr, r#in],
        Expr::Substring { expr, substring_from, substring_for, .. } => {
            let mut v: Vec<&Expr> = vec![expr];
            v.extend(substring_from.as_deref());
            v.extend(substring_for.as_deref());
            v
        }
        Expr::Trim { expr, trim_what, .. } => {
            let mut v: Vec<&Expr> = vec![expr];
            v.extend(trim_what.as_deref());
            v
        }
        Expr::Case { operand, conditions, else_result, .. } => {
            let mut v: Vec<&Expr> = Vec::new();
            v.extend(operand.as_deref());
            for c in conditions {
                v.push(&c.condition);
                v.push(&c.result);
            }
            v.extend(else_result.as_deref());
            v
        }
        Expr::Tuple(l) => l.iter().collect(),
        _ => Vec::new(),
    }
}

/// Columnas referenciadas en una expresión. Con `fuera_de_agregados`, no
/// entra en los agregados ni en las funciones de ventana.
fn columnas_de_expr<'e>(e: &'e Expr, r: &mut Vec<RefCol<'e>>, fuera_de_agregados: bool) {
    match e {
        Expr::Identifier(id) => {
            if id.quote_style != Some('\'') && !NO_COLUMNAS.iter().any(|x| id.value.eq_ignore_ascii_case(x)) {
                r.push(RefCol { calificador: None, nombre: id });
            }
        }
        Expr::CompoundIdentifier(ids) if ids.len() >= 2 => {
            r.push(RefCol { calificador: Some(&ids[ids.len() - 2]), nombre: &ids[ids.len() - 1] })
        }
        Expr::Function(f) => {
            if fuera_de_agregados && (es_agregado(f) || f.over.is_some()) {
                return;
            }
            let unidad = PRIMERO_ES_UNIDAD.iter().any(|u| nombre_funcion(f).eq_ignore_ascii_case(u));
            if let FunctionArguments::List(l) = &f.args {
                for (i, a) in l.args.iter().enumerate() {
                    if unidad && i == 0 {
                        continue;
                    }
                    if let FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) | FunctionArg::Named { arg: FunctionArgExpr::Expr(x), .. } = a {
                        columnas_de_expr(x, r, fuera_de_agregados);
                    }
                }
            }
        }
        otro => {
            for h in hijos(otro) {
                columnas_de_expr(h, r, fuera_de_agregados);
            }
        }
    }
}

fn contiene_agregado(e: &Expr) -> bool {
    match e {
        Expr::Function(f) => {
            es_agregado(f)
                || matches!(&f.args, FunctionArguments::List(l) if l.args.iter().any(|a| matches!(a, FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) if contiene_agregado(x))))
        }
        otro => hijos(otro).into_iter().any(contiene_agregado),
    }
}

fn contiene_subconsulta(e: &Expr) -> bool {
    match e {
        Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => true,
        Expr::Function(f) => matches!(&f.args, FunctionArguments::Subquery(_))
            || matches!(&f.args, FunctionArguments::List(l) if l.args.iter().any(|a| matches!(a, FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) if contiene_subconsulta(x)))),
        otro => hijos(otro).into_iter().any(contiene_subconsulta),
    }
}

/// Partes unidas por AND del nivel superior.
fn conjunciones(e: &Expr) -> Vec<&Expr> {
    match e {
        Expr::BinaryOp { left, op: BinaryOperator::And, right } => {
            let mut v = conjunciones(left);
            v.extend(conjunciones(right));
            v
        }
        Expr::Nested(x) => conjunciones(x),
        otro => vec![otro],
    }
}

/// Texto comparable de una expresión (sin mayúsculas ni espacios ni
/// comillas).
fn normalizar(e: &Expr) -> String {
    e.to_string().chars().filter(|c| !c.is_whitespace() && !matches!(c, '"' | '`' | '[' | ']')).flat_map(char::to_lowercase).collect()
}

/// ¿Hay que pedir confirmación antes de ejecutar? Verdadero si algún
/// diagnóstico es [`Severidad::Peligro`].
pub fn requiere_confirmacion(diagnosticos: &[Diagnostico]) -> bool {
    diagnosticos.iter().any(|d| d.severidad == Severidad::Peligro)
}

/// Clase de sentencia, para decidir permisos (conexión de solo lectura),
/// confirmaciones y si el resultado es una cuadrícula o un recuento.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClaseSentencia {
    /// SELECT, WITH … SELECT, SHOW, EXPLAIN, PRAGMA de lectura, VALUES.
    Lectura,
    /// INSERT, UPDATE, DELETE, MERGE, REPLACE.
    Modificacion,
    /// CREATE, ALTER, DROP, TRUNCATE, RENAME, COMMENT.
    Definicion,
    /// BEGIN, COMMIT, ROLLBACK, SAVEPOINT.
    Transaccion,
    /// GRANT, REVOKE, SET, USE, CALL/EXEC y lo demás.
    Otra,
}

/// Clasifica una sentencia por su primera palabra (y por el AST si hace
/// falta: `WITH … DELETE`). No falla nunca: lo desconocido es `Otra`.
pub fn clasificar(dialecto: Dialecto, sentencia: &str) -> ClaseSentencia {
    let a = Analisis::new(dialecto, sentencia);
    // Primera palabra (saltando paréntesis de apertura).
    let Some(k0) = (0..a.sig.len()).find(|&k| a.t(k).es_palabra()) else {
        return ClaseSentencia::Otra;
    };
    let palabra = |k: usize| if k < a.sig.len() { a.t(k).valor.to_ascii_uppercase() } else { String::new() };
    let hay = |p: &str| (0..a.sig.len()).any(|k| a.es(k, p));
    let primera = palabra(k0);
    match primera.as_str() {
        "SELECT" => {
            let into = (0..a.sig.len()).any(|k| a.prof[k] == a.prof[k0] && a.es(k, "INTO"));
            if !into {
                ClaseSentencia::Lectura
            } else if matches!(dialecto, Dialecto::Postgres | Dialecto::SqlServer) {
                ClaseSentencia::Definicion
            } else {
                ClaseSentencia::Otra
            }
        }
        "WITH" => {
            // Cuerpo principal (nivel 0) y CTE que modifican (PostgreSQL).
            let modifica = |k: usize| ["INSERT", "UPDATE", "DELETE", "MERGE"].iter().any(|p| a.es(k, p));
            for k in k0 + 1..a.sig.len() {
                if a.prof[k] == a.prof[k0] && (modifica(k) || a.es(k, "SELECT")) {
                    if modifica(k) {
                        return ClaseSentencia::Modificacion;
                    }
                    break;
                }
            }
            if (1..a.sig.len()).any(|k| a.t(k - 1).es_signo("(") && modifica(k)) {
                ClaseSentencia::Modificacion
            } else {
                ClaseSentencia::Lectura
            }
        }
        "EXPLAIN" | "DESCRIBE" | "DESC" => {
            let analiza = hay("ANALYZE") || hay("ANALYSE");
            if analiza && ["INSERT", "UPDATE", "DELETE", "MERGE"].iter().any(|p| hay(p)) {
                ClaseSentencia::Modificacion
            } else {
                ClaseSentencia::Lectura
            }
        }
        "SHOW" | "VALUES" | "TABLE" => ClaseSentencia::Lectura,
        "PRAGMA" => {
            let punto = a.sig.get(k0 + 2).is_some_and(|&i| a.toks[i].es_signo("."));
            let nombre = if punto { palabra(k0 + 3) } else { palabra(k0 + 1) };
            let escribe = ["OPTIMIZE", "WAL_CHECKPOINT", "INCREMENTAL_VACUUM", "SHRINK_MEMORY"].contains(&nombre.as_str());
            if (0..a.sig.len()).any(|k| a.t(k).es_signo("=")) || escribe {
                ClaseSentencia::Otra
            } else {
                ClaseSentencia::Lectura
            }
        }
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "REPLACE" | "UPSERT" | "LOAD" => ClaseSentencia::Modificacion,
        "COPY" => {
            if hay("FROM") && !a.sig.get(k0 + 1).is_some_and(|&i| a.toks[i].es_signo("(")) {
                ClaseSentencia::Modificacion
            } else {
                ClaseSentencia::Otra
            }
        }
        "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "COMMENT" => ClaseSentencia::Definicion,
        "BEGIN" => {
            if dialecto == Dialecto::SqlServer && !matches!(palabra(k0 + 1).as_str(), "TRAN" | "TRANSACTION" | "DISTRIBUTED") {
                ClaseSentencia::Otra
            } else {
                ClaseSentencia::Transaccion
            }
        }
        "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "ABORT" => ClaseSentencia::Transaccion,
        "END" if dialecto != Dialecto::SqlServer => ClaseSentencia::Transaccion,
        "SAVE" if dialecto == Dialecto::SqlServer => ClaseSentencia::Transaccion,
        _ => ClaseSentencia::Otra,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogo::ejemplo;

    fn diags(sql: &str) -> Vec<Diagnostico> {
        validar(&ejemplo::tienda(), sql, &OpcionesValidacion::default())
    }

    fn codigos(sql: &str) -> Vec<CodigoDiagnostico> {
        diags(sql).into_iter().map(|d| d.codigo).collect()
    }

    fn en(d: Dialecto, sql: &str) -> Vec<CodigoDiagnostico> {
        let mut c = ejemplo::tienda();
        c.dialecto = d;
        validar(&c, sql, &OpcionesValidacion::default()).into_iter().map(|x| x.codigo).collect()
    }

    /// Aplica un arreglo al texto.
    fn aplicar(sql: &str, a: &Arreglo) -> String {
        format!("{}{}{}", &sql[..a.rango.start], a.reemplazo, &sql[a.rango.end..])
    }

    #[test]
    fn mensajes_de_sqlparser_en_espanol() {
        // La versión de sqlparser en uso da este mensaje sin «:» tras
        // «Expected»: también se traduce.
        let d = diags("SELECT  FROM pedidos");
        assert!(d.iter().all(|x| !x.mensaje.contains("Expected")), "{:?}", d.iter().map(|x| &x.mensaje).collect::<Vec<_>>());
    }

    #[test]
    fn clasifica_sentencias() {
        use ClaseSentencia::*;
        let d = Dialecto::Postgres;
        for (s, c) in [
            ("SELECT 1", Lectura),
            ("  (SELECT 1) UNION SELECT 2", Lectura),
            ("with x as (select 1) select * from x", Lectura),
            ("WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x", Modificacion),
            ("WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x", Modificacion),
            ("EXPLAIN SELECT 1", Lectura),
            ("EXPLAIN ANALYZE DELETE FROM t", Modificacion),
            ("SHOW search_path", Lectura),
            ("insert into t values (1)", Modificacion),
            ("UPDATE t SET a = 1", Modificacion),
            ("MERGE INTO t USING s ON 1=1 WHEN MATCHED THEN DELETE", Modificacion),
            ("CREATE TABLE t (a int)", Definicion),
            ("DROP TABLE t", Definicion),
            ("TRUNCATE t", Definicion),
            ("COMMENT ON TABLE t IS 'x'", Definicion),
            ("SELECT * INTO nueva FROM t", Definicion),
            ("BEGIN", Transaccion),
            ("COMMIT", Transaccion),
            ("ROLLBACK TO SAVEPOINT a", Transaccion),
            ("GRANT SELECT ON t TO u", Otra),
            ("SET search_path = x", Otra),
            ("CALL p()", Otra),
            ("COPY t FROM '/tmp/x.csv'", Modificacion),
            ("-- solo comentario", Otra),
            ("", Otra),
        ] {
            assert_eq!(clasificar(d, s), c, "{s}");
        }
        assert_eq!(clasificar(Dialecto::Sqlite, "PRAGMA table_info(t)"), Lectura);
        assert_eq!(clasificar(Dialecto::Sqlite, "PRAGMA foreign_keys = ON"), Otra);
        assert_eq!(clasificar(Dialecto::Sqlite, "END"), Transaccion);
        assert_eq!(clasificar(Dialecto::MySql, "REPLACE INTO t VALUES (1)"), Modificacion);
        assert_eq!(clasificar(Dialecto::MySql, "DESCRIBE t"), Lectura);
        assert_eq!(clasificar(Dialecto::MySql, "SELECT a INTO @x FROM t"), Otra);
        assert_eq!(clasificar(Dialecto::MySql, "START TRANSACTION"), Transaccion);
        assert_eq!(clasificar(Dialecto::SqlServer, "BEGIN TRAN"), Transaccion);
        assert_eq!(clasificar(Dialecto::SqlServer, "BEGIN SELECT 1 END"), Otra);
        assert_eq!(clasificar(Dialecto::SqlServer, "EXEC sp_who"), Otra);
        assert_eq!(clasificar(Dialecto::SqlServer, "SAVE TRANSACTION a"), Transaccion);
    }

    #[test]
    fn update_y_delete_sin_where() {
        let v = diags("UPDATE clientes SET pais = 'ES'");
        assert_eq!(v.len(), 1, "{v:?}");
        assert_eq!(v[0].codigo, CodigoDiagnostico::UpdateSinWhere);
        assert_eq!(v[0].severidad, Severidad::Peligro);
        assert!(v[0].mensaje.contains("~1.200 filas de clientes"), "{}", v[0].mensaje);
        assert!(requiere_confirmacion(&v));
        let sql = "UPDATE clientes SET pais = 'ES'";
        assert_eq!(aplicar(sql, &v[0].arreglos[0]), "UPDATE clientes SET pais = 'ES' WHERE ");
        let v = diags("DELETE FROM pedidos");
        assert_eq!(v[0].codigo, CodigoDiagnostico::DeleteSinWhere);
        assert!(v[0].mensaje.contains("~2,5 M filas de pedidos"), "{}", v[0].mensaje);
        // RETURNING va después del WHERE.
        let sql = "DELETE FROM pedidos RETURNING id";
        let v = diags(sql);
        assert_eq!(aplicar(sql, &v[0].arreglos[0]), "DELETE FROM pedidos WHERE  RETURNING id");
        // Sin falsos positivos.
        for sql in [
            "UPDATE clientes SET pais = 'ES' WHERE id = 1",
            "DELETE FROM pedidos WHERE total < 0",
            "UPDATE clientes SET pais = (SELECT 'x' FROM pedidos WHERE id = 1) WHERE id = 2",
            "SELECT * FROM clientes WHERE id = 1 FOR UPDATE",
            "INSERT INTO clientes (id, nombre, pais) VALUES (1, 'a', 'b') ON CONFLICT (id) DO UPDATE SET pais = 'c'",
            "SELECT 'DELETE FROM pedidos'",
            "-- DELETE FROM pedidos\nSELECT 1",
        ] {
            assert!(!requiere_confirmacion(&diags(sql)), "{sql}: {:?}", diags(sql));
        }
        assert!(en(Dialecto::MySql, "DELETE FROM pedidos ORDER BY id LIMIT 10").is_empty());
        assert!(en(Dialecto::MySql, "UPDATE clientes c JOIN pedidos p ON p.cliente_id = c.id SET c.pais = 'x'").is_empty());
        assert!(en(Dialecto::SqlServer, "UPDATE TOP (10) pedidos SET total = 0").is_empty());
        assert!(en(Dialecto::MySql, "INSERT INTO clientes (id) VALUES (1) ON DUPLICATE KEY UPDATE pais = NULL").is_empty());
        // Con WITH delante también cuenta.
        assert_eq!(codigos("WITH x AS (SELECT 1) DELETE FROM pedidos"), vec![CodigoDiagnostico::DeleteSinWhere]);
    }

    #[test]
    fn destructivas() {
        let v = diags("DROP TABLE pedidos");
        assert_eq!(v[0].codigo, CodigoDiagnostico::Destructiva);
        assert_eq!(v[0].severidad, Severidad::Peligro);
        assert!(v[0].mensaje.contains("pedidos y sus ~2,5 M filas"), "{}", v[0].mensaje);
        assert!(requiere_confirmacion(&diags("TRUNCATE TABLE clientes")));
        assert!(requiere_confirmacion(&diags("ALTER TABLE clientes DROP COLUMN pais")));
        assert!(requiere_confirmacion(&en(Dialecto::MySql, "ALTER TABLE clientes DROP pais").into_iter().map(|c| Diagnostico { codigo: c, severidad: Severidad::Peligro, mensaje: String::new(), ayuda: None, rango: 0..0, arreglos: vec![] }).collect::<Vec<_>>()));
        assert!(en(Dialecto::MySql, "ALTER TABLE clientes DROP INDEX idx").is_empty());
        let v = diags("DROP VIEW resumen");
        assert_eq!(v[0].severidad, Severidad::Aviso);
        assert!(!requiere_confirmacion(&v));
        assert!(diags("ALTER TABLE clientes ADD COLUMN x int").is_empty());
        assert!(en(Dialecto::MySql, "DROP TABLE pedidos").len() == 1);
    }

    #[test]
    fn igual_a_nulo() {
        let sql = "SELECT * FROM clientes WHERE pais = NULL OR nombre <> NULL";
        let v = diags(sql);
        let n: Vec<&Diagnostico> = v.iter().filter(|d| d.codigo == CodigoDiagnostico::IgualNulo).collect();
        assert_eq!(n.len(), 2);
        assert_eq!(aplicar(sql, &n[0].arreglos[0]), "SELECT * FROM clientes WHERE pais IS NULL OR nombre <> NULL");
        assert_eq!(n[1].arreglos[0].reemplazo, "IS NOT NULL");
        for sql in [
            "UPDATE clientes SET pais = NULL WHERE id = 1",
            "UPDATE clientes SET pais = NULL, nombre = NULL WHERE id = 1",
            "SELECT * FROM clientes WHERE pais IS NULL",
            "SELECT * FROM clientes WHERE pais IS NOT DISTINCT FROM NULL",
        ] {
            assert!(!codigos(sql).contains(&CodigoDiagnostico::IgualNulo), "{sql}");
        }
        assert!(en(Dialecto::SqlServer, "DECLARE @x int = NULL").is_empty());
        assert!(en(Dialecto::SqlServer, "SET @x = NULL").is_empty());
        assert!(en(Dialecto::MySql, "SET @x = NULL").is_empty());
    }

    #[test]
    fn tablas_y_columnas() {
        let v = diags("SELECT nombr FROM clientes");
        assert_eq!(v.len(), 1, "{v:?}");
        assert_eq!(v[0].codigo, CodigoDiagnostico::ColumnaInexistente);
        assert!(v[0].mensaje.contains("«nombr» en clientes. ¿«nombre»?"), "{}", v[0].mensaje);
        assert_eq!(v[0].rango, 7..12);
        assert_eq!(v[0].arreglos[0].reemplazo, "nombre");
        let v = diags("SELECT * FROM pedido");
        assert_eq!(v[0].codigo, CodigoDiagnostico::TablaInexistente);
        assert!(v[0].mensaje.contains("¿«pedidos»?"));
        assert_eq!(v[0].rango, 14..20);
        let v = diags("SELECT c.nombre, p.totl FROM clientes c JOIN pedidos p ON p.cliente_id = c.id");
        assert_eq!(codigos_de(&v), vec![CodigoDiagnostico::ColumnaInexistente]);
        assert!(v[0].mensaje.contains("en pedidos"));
        // Ambigua.
        let sql = "SELECT id FROM clientes c JOIN pedidos p ON p.cliente_id = c.id";
        let v = diags(sql);
        assert_eq!(codigos_de(&v), vec![CodigoDiagnostico::ColumnaAmbigua]);
        assert!(v[0].mensaje.contains("«id» está en c y en p"), "{}", v[0].mensaje);
        assert_eq!(aplicar(sql, &v[0].arreglos[0]), "SELECT c.id FROM clientes c JOIN pedidos p ON p.cliente_id = c.id");
        // DML.
        assert_eq!(codigos("UPDATE clientes SET nombe = 'a' WHERE id = 1"), vec![CodigoDiagnostico::ColumnaInexistente]);
        assert_eq!(codigos("INSERT INTO clientes (id, nombe) VALUES (1, 'a')"), vec![CodigoDiagnostico::ColumnaInexistente]);
        assert_eq!(codigos("DELETE FROM pedidos WHERE totl > 1"), vec![CodigoDiagnostico::ColumnaInexistente]);
    }

    fn codigos_de(v: &[Diagnostico]) -> Vec<CodigoDiagnostico> {
        v.iter().map(|d| d.codigo).collect()
    }

    #[test]
    fn sin_falsos_positivos_de_nombres() {
        for sql in [
            "SELECT nombre AS n FROM clientes ORDER BY n",
            "SELECT pais, count(*) AS total FROM clientes GROUP BY pais HAVING count(*) > 1 ORDER BY total DESC",
            "SELECT * FROM clientes c WHERE EXISTS (SELECT 1 FROM pedidos p WHERE p.cliente_id = c.id)",
            "SELECT id FROM clientes WHERE id IN (SELECT cliente_id FROM pedidos)",
            "WITH grandes AS (SELECT cliente_id, total FROM pedidos WHERE total > 100) SELECT cliente_id FROM grandes",
            "SELECT x.n FROM (SELECT nombre AS n FROM clientes) x",
            "SELECT * FROM information_schema.tables",
            "SELECT * FROM pg_catalog.pg_class",
            "SELECT current_date, now(), CURRENT_TIMESTAMP",
            "SELECT nombre FROM clientes JOIN pedidos USING (id)",
            "SELECT id FROM clientes NATURAL JOIN pedidos",
            "CREATE TABLE nueva (a int); SELECT a FROM nueva",
            "SELECT * FROM otra_bd.tabla",
            "SELECT * FROM generate_series(1, 10) g",
            "SELECT 1",
            "SELECT \"nombre\" FROM clientes",
            "SELECT c.* FROM clientes c",
            "SELECT * FROM clientes WHERE nombre = $1 AND pais = :pais",
            "INSERT INTO clientes (id, nombre) SELECT id, 'x' FROM pedidos WHERE total > 0",
            "SELECT nombre FROM clientes UNION SELECT pais FROM clientes ORDER BY 1",
        ] {
            let v = diags(sql);
            assert!(v.is_empty(), "{sql}: {v:?}");
        }
        assert!(en(Dialecto::SqlServer, "SELECT DATEADD(day, 1, GETDATE()), DATEDIFF(month, '20260101', GETDATE())").is_empty());
        assert!(en(Dialecto::SqlServer, "SELECT * FROM #temporal").is_empty());
        assert!(en(Dialecto::MySql, "SELECT TIMESTAMPDIFF(DAY, '2026-01-01', NOW())").is_empty());
        assert!(en(Dialecto::MySql, "SELECT * FROM clientes WHERE nombre = \"Ana\"").is_empty());
        assert!(en(Dialecto::Sqlite, "SELECT rowid, * FROM clientes WHERE rowid > 5 LIMIT 5").is_empty());
        assert!(en(Dialecto::Sqlite, "SELECT * FROM sqlite_master").is_empty());
        // Sin catálogo: nada sobre nombres.
        let vacio = Catalogo::vacio(Dialecto::Postgres);
        assert!(validar(&vacio, "SELECT xyz FROM nada", &OpcionesValidacion::default()).is_empty());
    }

    #[test]
    fn producto_cartesiano() {
        let sql = "SELECT * FROM clientes c, pedidos p";
        let v = diags(sql);
        let d = v.iter().find(|d| d.codigo == CodigoDiagnostico::ProductoCartesiano).unwrap();
        assert!(d.mensaje.contains("c y p no están unidas: saldrán 1.200 × 2,5 M filas"), "{}", d.mensaje);
        assert_eq!(aplicar(sql, &d.arreglos[0]), "SELECT * FROM clientes c, pedidos p WHERE p.cliente_id = c.id");
        let sql = "SELECT * FROM clientes c, pedidos p WHERE c.pais = 'ES' ORDER BY 1";
        let d = diags(sql).into_iter().find(|d| d.codigo == CodigoDiagnostico::ProductoCartesiano).unwrap();
        assert_eq!(aplicar(sql, &d.arreglos[0]), "SELECT * FROM clientes c, pedidos p WHERE c.pais = 'ES' AND p.cliente_id = c.id ORDER BY 1");
        for sql in [
            "SELECT * FROM clientes c, pedidos p WHERE p.cliente_id = c.id",
            "SELECT * FROM clientes c JOIN pedidos p ON p.cliente_id = c.id",
            "SELECT * FROM clientes c CROSS JOIN pedidos p",
            "SELECT * FROM clientes c, pedidos p WHERE cliente_id = c.id",
            "SELECT * FROM clientes c LEFT JOIN pedidos p ON true",
        ] {
            assert!(!codigos(sql).contains(&CodigoDiagnostico::ProductoCartesiano), "{sql}: {:?}", diags(sql));
        }
        // JOIN sin ON en MySQL.
        assert!(en(Dialecto::MySql, "SELECT * FROM clientes c JOIN pedidos p").contains(&CodigoDiagnostico::ProductoCartesiano));
    }

    #[test]
    fn group_by_incompleto() {
        let sql = "SELECT pais, nombre, count(*) FROM clientes GROUP BY pais";
        let v = diags(sql);
        assert_eq!(codigos_de(&v), vec![CodigoDiagnostico::FaltaEnGroupBy]);
        assert!(v[0].mensaje.contains("nombre no está en GROUP BY"));
        assert_eq!(aplicar(sql, &v[0].arreglos[0]), "SELECT pais, nombre, count(*) FROM clientes GROUP BY pais, nombre");
        let sql = "SELECT pais, count(*) FROM clientes WHERE id > 3";
        let v = diags(sql);
        assert_eq!(codigos_de(&v), vec![CodigoDiagnostico::FaltaEnGroupBy]);
        assert_eq!(aplicar(sql, &v[0].arreglos[0]), "SELECT pais, count(*) FROM clientes WHERE id > 3 GROUP BY pais");
        // En SQLite y MariaDB se ejecuta, pero se avisa.
        let mut c = ejemplo::tienda();
        c.dialecto = Dialecto::Sqlite;
        let v = validar(&c, "SELECT pais, nombre, count(*) FROM clientes GROUP BY pais", &OpcionesValidacion::default());
        assert_eq!(v[0].severidad, Severidad::Aviso);
        for sql in [
            "SELECT pais, count(*) FROM clientes GROUP BY pais",
            "SELECT pais AS p, count(*) FROM clientes GROUP BY p",
            "SELECT pais, count(*) FROM clientes GROUP BY 1",
            "SELECT upper(pais), count(*) FROM clientes GROUP BY upper(pais)",
            "SELECT c.id, c.nombre, count(p.id) FROM clientes c JOIN pedidos p ON p.cliente_id = c.id GROUP BY c.id",
            "SELECT count(*), max(total) FROM pedidos",
            "SELECT pais, count(*) OVER () FROM clientes",
            "SELECT 'x', count(*) FROM clientes",
            "SELECT pais, count(*) FROM clientes GROUP BY ROLLUP (pais)",
        ] {
            assert!(diags(sql).is_empty(), "{sql}: {:?}", diags(sql));
        }
    }

    #[test]
    fn asterisco_en_tabla_grande() {
        let v = diags("SELECT * FROM pedidos");
        assert_eq!(codigos_de(&v), vec![CodigoDiagnostico::SelectAsteriscoGrande]);
        assert!(v[0].mensaje.contains("pedidos (~2,5 M filas)"));
        assert_eq!(aplicar("SELECT * FROM pedidos", &v[0].arreglos[0]), "SELECT * FROM pedidos LIMIT 1000");
        let mut c = ejemplo::tienda();
        c.dialecto = Dialecto::SqlServer;
        let v = validar(&c, "SELECT DISTINCT * FROM pedidos", &OpcionesValidacion::default());
        assert_eq!(aplicar("SELECT DISTINCT * FROM pedidos", &v[0].arreglos[0]), "SELECT DISTINCT TOP (1000) * FROM pedidos");
        for sql in [
            "SELECT * FROM pedidos LIMIT 10",
            "SELECT * FROM pedidos WHERE id = 1",
            "SELECT * FROM clientes",
            "SELECT id, total FROM pedidos",
            "SELECT count(*) FROM pedidos",
            "INSERT INTO clientes SELECT * FROM pedidos",
        ] {
            assert!(!codigos(sql).contains(&CodigoDiagnostico::SelectAsteriscoGrande), "{sql}");
        }
        assert!(en(Dialecto::SqlServer, "SELECT TOP 5 * FROM pedidos").is_empty());
        let op = OpcionesValidacion { filas_tabla_grande: 1000, ..Default::default() };
        assert!(!validar(&ejemplo::tienda(), "SELECT * FROM clientes", &op).is_empty());
        let op = OpcionesValidacion { desactivadas: vec![CodigoDiagnostico::SelectAsteriscoGrande], ..Default::default() };
        assert!(validar(&ejemplo::tienda(), "SELECT * FROM pedidos", &op).is_empty());
    }

    #[test]
    fn not_in_like_y_orden() {
        let v = diags("SELECT id FROM clientes WHERE id NOT IN (SELECT cliente_id FROM pedidos)");
        assert_eq!(codigos_de(&v), vec![CodigoDiagnostico::NotInConNulos]);
        assert!(diags("SELECT id FROM clientes WHERE id NOT IN (SELECT cliente_id FROM pedidos WHERE cliente_id IS NOT NULL)").is_empty());
        assert!(diags("SELECT id FROM pedidos WHERE id NOT IN (SELECT id FROM clientes)").is_empty());
        let v = diags("SELECT id FROM clientes WHERE nombre LIKE '%ana%'");
        assert_eq!(codigos_de(&v), vec![CodigoDiagnostico::LikeSinIndice]);
        assert_eq!(v[0].severidad, Severidad::Consejo);
        assert!(diags("SELECT id FROM clientes WHERE nombre LIKE 'ana%'").is_empty());
        let sql = "SELECT * FROM (SELECT id FROM clientes ORDER BY nombre DESC) x";
        let v = diags(sql);
        assert_eq!(codigos_de(&v), vec![CodigoDiagnostico::OrdenInnecesario]);
        assert_eq!(aplicar(sql, &v[0].arreglos[0]), "SELECT * FROM (SELECT id FROM clientes ) x");
        assert!(diags("SELECT * FROM (SELECT id FROM clientes ORDER BY nombre LIMIT 5) x").is_empty());
        assert!(diags("SELECT id FROM clientes ORDER BY nombre").is_empty());
    }

    #[test]
    fn sintaxis() {
        let v = diags("SELECT 'sin cerrar FROM clientes");
        assert_eq!(codigos_de(&v), vec![CodigoDiagnostico::Sintaxis]);
        assert!(v[0].mensaje.starts_with("Falta cerrar un texto"));
        assert_eq!(v[0].rango.start, 7);
        let v = diags("SELECT (1 + 2 FROM clientes");
        assert_eq!(codigos_de(&v), vec![CodigoDiagnostico::Sintaxis]);
        assert_eq!(v[0].mensaje, "Falta cerrar un paréntesis");
        let v = diags("SELECT 1)");
        assert_eq!(v[0].mensaje, "Sobra un paréntesis de cierre");
        let sql = "SELEC * FROM clientes";
        let v = diags(sql);
        assert_eq!(codigos_de(&v), vec![CodigoDiagnostico::Sintaxis]);
        assert!(v[0].mensaje.contains("«SELEC»"), "{}", v[0].mensaje);
        assert_eq!(aplicar(sql, &v[0].arreglos[0]), "SELECT * FROM clientes");
        let v = diags("SELECT * FROM clientes WHERE");
        assert!(v[0].mensaje.contains("incompleta"), "{}", v[0].mensaje);
        // Rangos sobre el script entero.
        let sql = "SELECT 1;\nSELECT nombr FROM clientes;";
        let v = diags(sql);
        assert_eq!(&sql[v[0].rango.clone()], "nombr");
        // DDL propio de un motor: no se marca como error.
        assert!(en(Dialecto::MySql, "CREATE TABLE x (a int) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4").is_empty());
        assert!(en(Dialecto::SqlServer, "CREATE PROCEDURE p AS BEGIN SELECT 1; END").is_empty());
    }

    #[test]
    fn rangos_validos_con_textos_raros() {
        use crate::lexico::pruebas::Azar;
        let piezas = [
            "SELECT", " * ", "FROM", " clientes", " c", ",", " pedidos", " WHERE", " id", " = ", "NULL", "'ñ'", "(", ")",
            " GROUP BY", " pais", " count(*)", ";", "\n", "UPDATE", " SET", "DELETE", " JOIN", " ON", "\"Año\"",
        ];
        let mut azar = Azar::new(5);
        for d in Dialecto::TODOS {
            let mut c = ejemplo::tienda();
            c.dialecto = d;
            for _ in 0..300 {
                let mut s = String::new();
                for _ in 0..azar.hasta(14) {
                    s.push_str(azar.elegir(&piezas));
                }
                for x in validar(&c, &s, &OpcionesValidacion::default()) {
                    assert!(x.rango.start <= x.rango.end && x.rango.end <= s.len(), "{d}: {s:?} {x:?}");
                    assert!(s.is_char_boundary(x.rango.start) && s.is_char_boundary(x.rango.end));
                    for a in &x.arreglos {
                        assert!(a.rango.end <= s.len() && s.is_char_boundary(a.rango.start) && s.is_char_boundary(a.rango.end));
                    }
                }
            }
        }
    }
}
