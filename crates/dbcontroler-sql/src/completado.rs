//! Autocompletado según el contexto del cursor y el esquema real.
//!
//! Reglas (ver docs/DISENO.md, «Autocompletado»):
//!
//! * Tras `FROM`, `JOIN`, `UPDATE`, `INTO`, `TABLE`: tablas y vistas (las
//!   del esquema por defecto primero) y esquemas.
//! * Tras `JOIN <tabla>` sin `ON`: uniones completas sugeridas por las
//!   claves foráneas con las tablas que ya están en la consulta
//!   (`JOIN pedidos p ON p.cliente_id = c.id`).
//! * Tras `alias.` o `tabla.`: columnas de esa tabla.
//! * En `SELECT`, `WHERE`, `ON`, `GROUP BY`, `ORDER BY`, `HAVING`, `SET`:
//!   columnas de las tablas de la consulta (calificadas si hay ambigüedad),
//!   alias, funciones del dialecto y palabras clave que encajan.
//! * Al principio de una sentencia: palabras clave de inicio y plantillas.
//!
//! La consulta casi nunca está completa mientras se escribe, así que el
//! análisis es tolerante: se trabaja sobre los tokens, no sobre el AST.

use serde::{Deserialize, Serialize};

use std::collections::{HashMap, HashSet};

use crate::analisis::{Analisis, TablaTexto};
use crate::catalogo::TablaCat;
use crate::dialecto::FamiliaFuncion;
use crate::lexico::{ClaseToken, TokenSql, dividir_sentencias};
use crate::{Catalogo, ColumnaCat, Dialecto, Rango, RefTabla, TipoTablaCat, plantillas};

/// Qué se sugiere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TipoSugerencia {
    Esquema,
    Tabla,
    Vista,
    Columna,
    Alias,
    /// Unión completa sugerida por una clave foránea.
    Union,
    PalabraClave,
    Funcion,
    Rutina,
    Plantilla,
}

/// Una sugerencia.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sugerencia {
    pub tipo: TipoSugerencia,
    /// Lo que se ve en la lista (`cliente_id`).
    pub etiqueta: String,
    /// Lo que se inserta; puede llevar marcadores `${1:…}` como las
    /// plantillas (ver [`crate::plantillas`]).
    pub insertar: String,
    /// Texto secundario: tipo de la columna, tabla de origen, firma…
    pub detalle: Option<String>,
    /// Ayuda más larga para el panel lateral de la lista.
    pub documentacion: Option<String>,
    /// Mayor es mejor. La lista viene ordenada.
    pub puntuacion: i32,
}

/// Contexto sintáctico detectado en el cursor (útil para la interfaz, que
/// cambia el título de la lista: «Tablas», «Columnas de pedidos»…).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Contexto {
    InicioSentencia,
    NombreTabla,
    TrasJoin { tabla_nueva: Option<RefTabla> },
    ColumnasDe { tabla: RefTabla },
    Expresion,
    ListaSeleccion,
    Desconocido,
}

/// Tabla mencionada en la consulta con su alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TablaEnConsulta {
    pub tabla: RefTabla,
    pub alias: Option<String>,
}

/// Resultado del autocompletado.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Completado {
    pub contexto: Contexto,
    /// Rango del texto que se reemplaza (la palabra a medio escribir).
    pub reemplazar: Rango,
    /// Prefijo ya escrito (para filtrar en la interfaz sin volver a llamar).
    pub prefijo: String,
    pub sugerencias: Vec<Sugerencia>,
}

/// Opciones del autocompletado.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpcionesCompletado {
    /// Máximo de sugerencias devueltas.
    pub maximo: usize,
    /// Palabras clave en mayúsculas al insertarlas.
    pub mayusculas: bool,
    /// Insertar alias automáticos al completar tablas (`pedidos p`).
    pub alias_automaticos: bool,
    /// Coincidencia difusa además de por prefijo (`cid` → `cliente_id`).
    pub difusa: bool,
}

impl Default for OpcionesCompletado {
    fn default() -> Self {
        OpcionesCompletado { maximo: 200, mayusculas: true, alias_automaticos: true, difusa: true }
    }
}

/// Calcula las sugerencias para el cursor (byte) dentro de `sql`. `sql` es
/// el texto completo del editor; solo se mira la sentencia del cursor.
pub fn completar(catalogo: &Catalogo, sql: &str, cursor: usize, opciones: &OpcionesCompletado) -> Completado {
    let d = catalogo.dialecto;
    let mut cursor = cursor.min(sql.len());
    while !sql.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let (base, texto) = sentencia_para_completar(d, sql, cursor);
    let a = Analisis::new(d, texto);
    let c = cursor - base;

    // Palabra a medio escribir.
    let mut prefijo = String::new();
    let mut inicio_prefijo = c;
    let mut citado = false;
    if let Some(t) = a.toks.iter().find(|t| t.rango.start < c && c <= t.rango.end) {
        match t.clase {
            ClaseToken::Identificador | ClaseToken::PalabraClave => {
                prefijo = texto[t.rango.start..c].to_string();
                inicio_prefijo = t.rango.start;
            }
            ClaseToken::IdentificadorCitado => {
                let (_, cierre) = d.comillas();
                let cerrado = t.texto.len() > 1 && (t.texto.ends_with(cierre) || t.texto.ends_with('"'));
                if !(cerrado && c == t.rango.end) {
                    let ini = t.rango.start + t.texto.chars().next().map_or(1, char::len_utf8);
                    prefijo = texto[ini.min(c)..c].to_string();
                    inicio_prefijo = t.rango.start;
                    citado = true;
                }
            }
            ClaseToken::Texto | ClaseToken::Comentario => {
                let cerrado = match t.clase {
                    ClaseToken::Texto => t.texto.len() > 1 && t.texto.ends_with('\''),
                    _ => t.texto.ends_with("*/") || t.texto.starts_with("--") && c < t.rango.end,
                };
                if c < t.rango.end || !cerrado || t.texto.starts_with("--") {
                    return Completado {
                        contexto: Contexto::Desconocido,
                        reemplazar: cursor..cursor,
                        prefijo: String::new(),
                        sugerencias: Vec::new(),
                    };
                }
            }
            ClaseToken::Numero | ClaseToken::Parametro => {
                return Completado {
                    contexto: Contexto::Desconocido,
                    reemplazar: cursor..cursor,
                    prefijo: String::new(),
                    sugerencias: Vec::new(),
                };
            }
            _ => {}
        }
    }
    // Tokens significativos antes de la palabra.
    let hasta = a.sig.iter().take_while(|&&i| a.toks[i].rango.end <= inicio_prefijo).count();

    let mut g = Generador {
        cat: catalogo,
        d,
        op: opciones,
        prefijo: prefijo.clone(),
        citado,
        sug: Vec::new(),
        docs: Vec::new(),
    };
    let contexto = g.generar(&a, hasta, c);
    let Generador { sug, docs, .. } = g;
    // Mejor primero; sin repetir etiquetas. La documentación de las tablas
    // se escribe solo para las que quedan.
    let mut orden: Vec<usize> = (0..sug.len()).collect();
    orden.sort_by(|&i, &j| {
        let (x, y) = (&sug[i], &sug[j]);
        y.puntuacion.cmp(&x.puntuacion).then_with(|| x.etiqueta.len().cmp(&y.etiqueta.len())).then_with(|| x.etiqueta.cmp(&y.etiqueta))
    });
    let mut vistos: HashSet<String> = HashSet::new();
    let mut huecos: Vec<Option<Sugerencia>> = sug.into_iter().map(Some).collect();
    let mut sugerencias = Vec::with_capacity(opciones.maximo.min(orden.len()));
    for i in orden {
        if sugerencias.len() >= opciones.maximo {
            break;
        }
        let Some(mut s) = huecos[i].take() else { continue };
        if !vistos.insert(s.etiqueta.to_lowercase()) {
            continue;
        }
        if s.documentacion.is_none()
            && let Some(t) = docs.get(i).copied().flatten()
        {
            s.documentacion = Some(documentacion_tabla(t));
        }
        sugerencias.push(s);
    }
    Completado { contexto, reemplazar: base + inicio_prefijo..cursor, prefijo, sugerencias }
}

/// Tablas (con alias) que aparecen en FROM y JOIN de la sentencia del
/// cursor. También lo usan la validación y la cuadrícula para saber qué se
/// puede editar.
///
/// Se devuelven las tablas del ámbito del cursor y de los ámbitos que lo
/// contienen (en una subconsulta correlacionada se ven también las de
/// fuera), sin las CTE. Si la tabla está en el catálogo se devuelve con su
/// esquema real.
pub fn tablas_de_la_consulta(catalogo: &Catalogo, sql: &str, cursor: usize) -> Vec<TablaEnConsulta> {
    let d = catalogo.dialecto;
    let mut cursor = cursor.min(sql.len());
    while !sql.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let (base, texto) = sentencia_para_completar(d, sql, cursor);
    let a = Analisis::new(d, texto);
    a.tablas_visibles(cursor - base)
        .into_iter()
        .filter(|t| !a.es_cte(t))
        .map(|t| TablaEnConsulta {
            tabla: resolver(catalogo, t)
                .map(|x| x.tabla.clone())
                .unwrap_or_else(|| RefTabla::en_base(t.base(), t.esquema(), t.nombre())),
            alias: t.alias.clone(),
        })
        .collect()
}

/// Sentencia sobre la que se completa: (byte de inicio, texto hasta el
/// final de la sentencia o hasta el cursor si está más allá).
fn sentencia_para_completar(d: Dialecto, sql: &str, cursor: usize) -> (usize, &str) {
    let sentencias = dividir_sentencias(d, sql);
    match sentencias.into_iter().take_while(|s| s.rango.start <= cursor).last() {
        None => (cursor, ""),
        Some(s) if cursor <= s.rango.end => (s.rango.start, &sql[s.rango.clone()]),
        Some(s) => {
            if sql[s.rango.end..cursor].trim().is_empty() {
                (s.rango.start, &sql[s.rango.start..cursor])
            } else {
                // Hay un separador entre la sentencia y el cursor: empieza otra.
                (cursor, "")
            }
        }
    }
}

/// Tabla del catálogo que corresponde a una tabla del texto.
/// Un nombre de tres partes de otra base no está en este catálogo.
pub(crate) fn resolver<'a>(cat: &'a Catalogo, t: &TablaTexto) -> Option<&'a TablaCat> {
    cat.tabla_en(t.base(), t.esquema(), t.nombre())
}

/// Cláusula en la que está el cursor (buscando hacia atrás al mismo nivel
/// de paréntesis).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clausula {
    Ninguna,
    Select,
    From,
    /// JOIN sin ON todavía (índice de JOIN).
    Join(usize),
    /// ON de una unión (índice de ON).
    On(usize),
    Where,
    Group,
    Order,
    Having,
    Set,
    Values,
    Limit,
    Returning,
    Into,
    Update,
    /// Dentro de un paréntesis sin cláusula propia (índice del `(`).
    Parentesis(usize),
}

fn clausula(a: &Analisis, hasta: usize) -> Clausula {
    let mut nivel = 0i32;
    for k in (0..hasta).rev() {
        let t = a.t(k);
        if t.es_signo(")") {
            nivel += 1;
            continue;
        }
        if t.es_signo("(") {
            if nivel == 0 {
                return Clausula::Parentesis(k);
            }
            nivel -= 1;
            continue;
        }
        if nivel > 0 || t.clase == ClaseToken::IdentificadorCitado {
            continue;
        }
        let previo = |p: &str| k > 0 && a.t(k - 1).es(p);
        let v = t.valor.to_ascii_uppercase();
        let r = match v.as_str() {
            "SELECT" | "TOP" => Clausula::Select,
            "FROM" => Clausula::From,
            "JOIN" | "APPLY" => Clausula::Join(k),
            "ON" if !a.es(k + 1, "DUPLICATE") && !a.es(k + 1, "CONFLICT") => Clausula::On(k),
            "WHERE" => Clausula::Where,
            "BY" if previo("GROUP") => Clausula::Group,
            "BY" if previo("ORDER") || previo("PARTITION") => Clausula::Order,
            "HAVING" => Clausula::Having,
            "SET" => Clausula::Set,
            "VALUES" => Clausula::Values,
            "LIMIT" | "OFFSET" | "FETCH" => Clausula::Limit,
            "RETURNING" => Clausula::Returning,
            "INTO" => Clausula::Into,
            "UPDATE" if previo("KEY") || previo("DO") => Clausula::Set,
            "UPDATE" => Clausula::Update,
            "USING" if !(k + 1 < a.sig.len() && a.t(k + 1).es_signo("(")) => Clausula::From,
            _ => continue,
        };
        return r;
    }
    Clausula::Ninguna
}

/// Palabras clave tras las que sigue una expresión (no la terminan).
const CONTINUAN: &[&str] = &[
    "SELECT", "DISTINCT", "ALL", "WHERE", "AND", "OR", "NOT", "ON", "BY", "HAVING", "WHEN", "THEN", "ELSE", "CASE",
    "IS", "IN", "LIKE", "ILIKE", "BETWEEN", "AS", "SET", "VALUES", "RETURNING", "EXISTS", "TOP", "ANY", "SOME",
    "INTERVAL", "ESCAPE", "GLOB", "REGEXP", "SIMILAR", "TO", "FROM", "JOIN", "USING", "LIMIT", "OFFSET",
];

/// ¿El token termina una expresión (lo siguiente sería un operador o una
/// palabra clave)?
fn termina_expresion(t: &TokenSql) -> bool {
    match t.clase {
        ClaseToken::Identificador | ClaseToken::IdentificadorCitado | ClaseToken::Numero | ClaseToken::Texto => true,
        ClaseToken::Parametro => true,
        ClaseToken::PalabraClave => !CONTINUAN.iter().any(|p| t.valor.eq_ignore_ascii_case(p)),
        ClaseToken::Puntuacion => t.texto == ")",
        ClaseToken::Operador => t.texto == "*",
        _ => false,
    }
}

struct Generador<'a> {
    cat: &'a Catalogo,
    d: Dialecto,
    op: &'a OpcionesCompletado,
    prefijo: String,
    citado: bool,
    sug: Vec<Sugerencia>,
    /// Tabla cuya documentación falta escribir, por sugerencia.
    docs: Vec<Option<&'a TablaCat>>,
}

impl Generador<'_> {
    fn generar(&mut self, a: &Analisis, hasta: usize, cursor: usize) -> Contexto {
        if hasta == 0 {
            self.inicio_sentencia();
            return Contexto::InicioSentencia;
        }
        let p1 = a.t(hasta - 1);
        let visibles: Vec<&TablaTexto> = a.tablas_visibles(cursor);
        let cl = clausula(a, hasta);

        // alias.columna o esquema.tabla
        if p1.es_signo(".") && hasta >= 2 && a.t(hasta - 2).es_palabra() {
            let calificador = a.t(hasta - 2).valor.clone();
            let esquema_previo = if hasta >= 4 && a.t(hasta - 3).es_signo(".") && a.t(hasta - 4).es_palabra() {
                Some(a.t(hasta - 4).valor.clone())
            } else {
                None
            };
            let inicio_nombre = if esquema_previo.is_some() { hasta - 4 } else { hasta - 2 };
            let en_tablas = inicio_nombre > 0 && {
                let x = a.t(inicio_nombre - 1);
                x.es("FROM")
                    || x.es("JOIN")
                    || x.es("UPDATE")
                    || x.es("INTO")
                    || x.es("TABLE")
                    || (x.es_signo(",") && cl == Clausula::From)
            };
            if en_tablas {
                // `base.esquema.`: solo si la base es la de este catálogo
                // (las tablas de otra base no se conocen aquí).
                if let Some(b) = &esquema_previo
                    && !self.cat.es_su_base(b)
                {
                    return Contexto::Desconocido;
                }
                self.tablas(Some(&calificador), false, &visibles);
                return Contexto::NombreTabla;
            }
            // ¿Alias o tabla de la consulta?
            let de_consulta = visibles
                .iter()
                .find(|t| t.visible() == calificador)
                .or_else(|| visibles.iter().find(|t| t.visible().eq_ignore_ascii_case(&calificador)))
                .and_then(|t| resolver(self.cat, t));
            let tabla = de_consulta.or_else(|| self.cat.tabla(esquema_previo.as_deref(), &calificador));
            if let Some(t) = tabla {
                self.columnas_de(t, None, 400);
                return Contexto::ColumnasDe { tabla: t.tabla.clone() };
            }
            if self.cat.esquemas.iter().any(|e| e.eq_ignore_ascii_case(&calificador)) {
                self.tablas(Some(&calificador), false, &visibles);
                return Contexto::NombreTabla;
            }
            return Contexto::Desconocido;
        }

        match cl {
            Clausula::From | Clausula::Join(_) | Clausula::Into | Clausula::Update
                if p1.es("FROM")
                    || p1.es("JOIN")
                    || p1.es("UPDATE")
                    || p1.es("INTO")
                    || p1.es("ONLY")
                    || p1.es("LATERAL")
                    || p1.es("USING")
                    || (p1.es_signo(",") && cl == Clausula::From) =>
            {
                let con_alias = matches!(cl, Clausula::From | Clausula::Join(_));
                if p1.es("JOIN") {
                    self.uniones_nuevas(&visibles);
                    self.tablas(None, con_alias, &visibles);
                    return Contexto::TrasJoin { tabla_nueva: None };
                }
                self.tablas(None, con_alias, &visibles);
                return Contexto::NombreTabla;
            }
            _ => {}
        }
        if p1.es("TABLE") || p1.es("DESCRIBE") || (p1.es("EXISTS") && hasta >= 3 && a.t(hasta - 3).es("TABLE")) {
            self.tablas(None, false, &visibles);
            return Contexto::NombreTabla;
        }
        if p1.es("AS") {
            // Se está escribiendo un alias.
            return Contexto::Desconocido;
        }

        match cl {
            Clausula::Join(kj) => {
                // Tras «JOIN tabla [alias]» sin ON.
                let nueva = a.tablas.iter().find(|t| t.introductor == kj);
                if let Some(n) = nueva {
                    self.condiciones_union(n, &visibles, true);
                }
                self.claves(&["ON", "USING", "AS", "WHERE", "INNER JOIN", "LEFT JOIN", "GROUP BY", "ORDER BY"], 260);
                Contexto::TrasJoin { tabla_nueva: nueva.and_then(|n| resolver(self.cat, n)).map(|t| t.tabla.clone()) }
            }
            Clausula::From => {
                let mut claves = vec!["WHERE", "JOIN", "INNER JOIN", "LEFT JOIN", "RIGHT JOIN", "CROSS JOIN", "GROUP BY", "ORDER BY", "AS"];
                if !matches!(self.d, Dialecto::MySql | Dialecto::MariaDb) {
                    claves.push("FULL JOIN");
                }
                if self.d != Dialecto::SqlServer {
                    claves.push("LIMIT");
                }
                claves.push("UNION");
                self.claves(&claves, 260);
                Contexto::Desconocido
            }
            Clausula::Into => {
                self.claves(&["VALUES", "SELECT", "DEFAULT VALUES"], 260);
                Contexto::Desconocido
            }
            Clausula::Update => {
                self.claves(&["SET"], 260);
                Contexto::Desconocido
            }
            Clausula::Set if p1.es("SET") || p1.es_signo(",") || p1.es("UPDATE") => {
                let destino = a
                    .tablas
                    .iter()
                    .find(|t| a.t(t.introductor).es("UPDATE") || a.t(t.introductor).es("INTO"))
                    .and_then(|t| resolver(self.cat, t));
                match destino {
                    Some(t) => {
                        self.columnas_de(t, Some(" = "), 300);
                        Contexto::ColumnasDe { tabla: t.tabla.clone() }
                    }
                    None => Contexto::Desconocido,
                }
            }
            Clausula::Parentesis(kp) => {
                // INSERT INTO t ( …
                let tabla_insert = a.tablas.iter().find(|t| {
                    a.t(t.introductor).es("INTO")
                        && a.sig.iter().position(|&i| a.toks[i].rango.start >= t.rango.end) == Some(kp)
                });
                if let Some(t) = tabla_insert.and_then(|t| resolver(self.cat, t)) {
                    if p1.es_signo("(") || p1.es_signo(",") {
                        self.columnas_de(t, None, 300);
                    }
                    return Contexto::ColumnasDe { tabla: t.tabla.clone() };
                }
                if kp > 0 && a.t(kp - 1).es_palabra() && a.es(kp.saturating_sub(2), "TABLE") {
                    // CREATE TABLE x ( …: definición de columnas.
                    return Contexto::Desconocido;
                }
                self.expresion(p1, &visibles, Clausula::Where);
                Contexto::Expresion
            }
            Clausula::Select => {
                if termina_expresion(p1) && !(p1.clase == ClaseToken::Numero && hasta >= 2 && a.t(hasta - 2).es("TOP")) {
                    self.claves(&["FROM"], 310);
                    self.claves(&["AS"], 300);
                    self.claves(&["AND", "OR", "OVER"], 60);
                } else {
                    self.columnas_consulta(&visibles, 250);
                    self.funciones(true);
                    if p1.es("SELECT") {
                        let mut c = vec!["DISTINCT", "*"];
                        if self.d == Dialecto::SqlServer {
                            c.push("TOP");
                        }
                        self.claves(&c, 200);
                    }
                    self.claves(&["CASE", "CAST", "NULL", "EXISTS"], 60);
                }
                Contexto::ListaSeleccion
            }
            Clausula::Limit | Clausula::Ninguna if hasta > 0 && cl == Clausula::Limit => {
                if termina_expresion(p1) {
                    self.claves(&["OFFSET"], 200);
                }
                Contexto::Desconocido
            }
            Clausula::Ninguna => {
                self.siguiente_palabra(p1);
                Contexto::Desconocido
            }
            otra => {
                self.expresion(p1, &visibles, otra);
                if let Clausula::On(k_on) = otra {
                    // Condiciones de la unión por claves foráneas.
                    if let Some(n) = a.tablas.iter().filter(|t| t.introductor < k_on && a.t(t.introductor).es("JOIN")).last()
                        && !termina_expresion(p1)
                    {
                        self.condiciones_union(n, &visibles, false);
                    }
                }
                Contexto::Expresion
            }
        }
    }

    fn kw(&self, p: &str) -> String {
        if self.op.mayusculas { p.to_uppercase() } else { p.to_lowercase() }
    }

    fn anadir(
        &mut self,
        tipo: TipoSugerencia,
        clave: &str,
        etiqueta: String,
        insertar: String,
        detalle: Option<String>,
        documentacion: Option<String>,
        base: i32,
    ) {
        let Some(m) = puntuar(&self.prefijo, clave, self.op.difusa) else {
            return;
        };
        self.sug.push(Sugerencia { tipo, etiqueta, insertar, detalle, documentacion, puntuacion: base + m });
        self.docs.push(None);
    }

    fn nombre(&self, n: &str) -> String {
        if self.citado { self.d.citar(n) } else { self.d.citar_si_hace_falta(n) }
    }

    fn claves(&mut self, lista: &[&str], base: i32) {
        for p in lista {
            let k = self.kw(p);
            self.anadir(TipoSugerencia::PalabraClave, p, k.clone(), k, None, None, base);
        }
    }

    fn inicio_sentencia(&mut self) {
        let mut v = vec![
            "SELECT", "INSERT INTO", "UPDATE", "DELETE FROM", "WITH", "CREATE TABLE", "CREATE VIEW", "CREATE INDEX",
            "ALTER TABLE", "DROP TABLE", "EXPLAIN", "COMMIT", "ROLLBACK",
        ];
        match self.d {
            Dialecto::MySql | Dialecto::MariaDb => {
                v.extend(["SHOW TABLES", "DESCRIBE", "USE", "START TRANSACTION", "REPLACE INTO", "TRUNCATE TABLE"])
            }
            Dialecto::Postgres => v.extend(["BEGIN", "EXPLAIN ANALYZE", "TRUNCATE TABLE", "VACUUM", "COMMENT ON"]),
            Dialecto::Sqlite => v.extend(["BEGIN", "PRAGMA", "VACUUM", "INSERT OR REPLACE INTO", "EXPLAIN QUERY PLAN"]),
            Dialecto::SqlServer => {
                v.extend(["BEGIN TRANSACTION", "EXEC", "DECLARE", "MERGE", "TRUNCATE TABLE", "SET NOCOUNT ON", "PRINT"])
            }
        }
        self.claves(&v, 250);
        for p in plantillas::de_serie(self.d) {
            let doc = format!("{}\n\n{}", p.descripcion, plantillas::expandir(&p.cuerpo).texto);
            self.anadir(TipoSugerencia::Plantilla, &p.atajo, p.atajo.clone(), p.cuerpo.clone(), Some(p.nombre.clone()), Some(doc), 100);
        }
    }

    /// Palabra siguiente cuando no hay cláusula reconocible.
    fn siguiente_palabra(&mut self, p1: &TokenSql) {
        let siguiente: &[&str] = match p1.valor.to_ascii_uppercase().as_str() {
            "INSERT" | "REPLACE" => &["INTO"],
            "DELETE" => &["FROM"],
            "CREATE" | "DROP" | "ALTER" => &["TABLE", "VIEW", "INDEX", "SCHEMA", "UNIQUE INDEX", "OR REPLACE VIEW", "TRIGGER", "FUNCTION", "PROCEDURE"],
            "WITH" => &["RECURSIVE"],
            "EXPLAIN" => &["SELECT", "ANALYZE", "QUERY PLAN"],
            "ORDER" | "GROUP" | "PARTITION" => &["BY"],
            "LEFT" | "RIGHT" | "FULL" => &["JOIN", "OUTER JOIN"],
            "INNER" | "CROSS" => &["JOIN"],
            _ => &[],
        };
        if !siguiente.is_empty() {
            self.claves(siguiente, 300);
            return;
        }
        let todas = self.d.palabras_clave();
        self.claves(&todas, 50);
    }

    /// Tablas y vistas (y esquemas si no hay calificador).
    fn tablas(&mut self, esquema: Option<&str>, con_alias: bool, visibles: &[&TablaTexto]) {
        let defecto = self.cat.esquema_por_defecto.clone();
        let existentes: Vec<String> = visibles.iter().map(|t| t.visible().to_string()).collect();
        let cat = self.cat;
        // Nombres que están en más de un esquema.
        let mut repetidos: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
        if esquema.is_none() {
            for t in &cat.tablas {
                *repetidos.entry(t.tabla.nombre.to_lowercase()).or_default() += 1;
            }
        }
        for t in &cat.tablas {
            let esq = t.tabla.esquema.as_deref();
            if let Some(e) = esquema
                && !esq.is_some_and(|x| x.eq_ignore_ascii_case(e))
            {
                continue;
            }
            if puntuar(&self.prefijo, &t.tabla.nombre, self.op.difusa).is_none() {
                continue;
            }
            let es_defecto = esq.is_none() || esq == defecto.as_deref();
            // Con el mismo nombre en varios esquemas se califica siempre:
            // sin calificar, el servidor elegiría según su ruta de búsqueda
            // (que un USE o un SET search_path cambian), no según la
            // sugerencia elegida.
            let homonima = esq.is_some() && repetidos.get(&t.tabla.nombre.to_lowercase()).is_some_and(|n| *n > 1);
            let mut insertar = if esquema.is_none() && (!es_defecto || homonima) {
                format!("{}.{}", self.d.citar_si_hace_falta(esq.unwrap_or_default()), self.nombre(&t.tabla.nombre))
            } else {
                self.nombre(&t.tabla.nombre)
            };
            if con_alias && self.op.alias_automaticos {
                insertar.push(' ');
                insertar.push_str(&alias_para(&t.tabla.nombre, &existentes));
            }
            let etiqueta = if esquema.is_none() && (!es_defecto || homonima) {
                format!("{}.{}", esq.unwrap_or_default(), t.tabla.nombre)
            } else {
                t.tabla.nombre.clone()
            };
            let (tipo, base) = match t.tipo {
                TipoTablaCat::Tabla | TipoTablaCat::TablaExterna => (TipoSugerencia::Tabla, 220),
                _ => (TipoSugerencia::Vista, 210),
            };
            let base = if es_defecto { base } else { base - 40 };
            let detalle = Some(match (t.tipo, t.filas_aprox) {
                (TipoTablaCat::Tabla, Some(n)) => format!("tabla · ~{} filas", miles(n)),
                (TipoTablaCat::Tabla, None) => "tabla".to_string(),
                (TipoTablaCat::Vista, _) => "vista".to_string(),
                (TipoTablaCat::VistaMaterializada, _) => "vista materializada".to_string(),
                (TipoTablaCat::TablaExterna, _) => "tabla externa".to_string(),
            });
            let antes = self.sug.len();
            self.anadir(tipo, &t.tabla.nombre, etiqueta, insertar, detalle, None, base);
            if self.sug.len() > antes
                && let Some(x) = self.docs.last_mut()
            {
                *x = Some(t);
            }
        }
        if esquema.is_none() {
            for e in &self.cat.esquemas {
                if Some(e) == defecto.as_ref() {
                    continue;
                }
                let ins = format!("{}.", self.d.citar_si_hace_falta(e));
                self.anadir(TipoSugerencia::Esquema, e, e.clone(), ins, Some("esquema".into()), None, 150);
            }
        }
    }

    /// Tras «JOIN»: tablas unidas por clave foránea con las de la consulta,
    /// con la condición completa.
    fn uniones_nuevas(&mut self, visibles: &[&TablaTexto]) {
        let existentes: Vec<String> = visibles.iter().map(|t| t.visible().to_string()).collect();
        let presentes: Vec<(&TablaTexto, &TablaCat)> =
            visibles.iter().filter_map(|t| resolver(self.cat, t).map(|c| (*t, c))).collect();
        let mut propuestas: Vec<(String, String, String)> = Vec::new();
        for (tt, tc) in &presentes {
            let q = self.d.citar_si_hace_falta(tt.visible());
            // Salientes: la tabla de la consulta apunta a otra.
            for f in &tc.foraneas {
                if let Some(dest) = self.cat.tabla(f.destino.esquema.as_deref(), &f.destino.nombre) {
                    let alias = alias_para(&dest.tabla.nombre, &existentes);
                    let cond = parejas(self.d, &alias, &f.columnas_destino, &q, &f.columnas);
                    propuestas.push((dest.tabla.nombre.clone(), self.ref_tabla(&dest.tabla), format!("{alias} ON {cond}")));
                }
            }
            // Entrantes: otra tabla apunta a la de la consulta.
            for otra in &self.cat.tablas {
                for f in &otra.foraneas {
                    if f.destino.nombre == tc.tabla.nombre
                        && (f.destino.esquema.is_none() || f.destino.esquema == tc.tabla.esquema)
                    {
                        let alias = alias_para(&otra.tabla.nombre, &existentes);
                        let cond = parejas(self.d, &alias, &f.columnas, &q, &f.columnas_destino);
                        propuestas.push((otra.tabla.nombre.clone(), self.ref_tabla(&otra.tabla), format!("{alias} ON {cond}")));
                    }
                }
            }
        }
        let on = self.kw("ON");
        for (clave, nombre, resto) in propuestas {
            let resto = resto.replacen("ON", &on, 1);
            let ins = format!("{nombre} {resto}");
            self.anadir(TipoSugerencia::Union, &clave, ins.clone(), ins, Some("unión por clave foránea".into()), None, 400);
        }
    }

    fn ref_tabla(&self, t: &RefTabla) -> String {
        match t.esquema.as_deref() {
            Some(e) if Some(e) != self.cat.esquema_por_defecto.as_deref() => self.d.calificado(Some(e), &t.nombre),
            _ => self.d.citar_si_hace_falta(&t.nombre),
        }
    }

    /// Condiciones ON entre la tabla `nueva` y las demás de la consulta.
    fn condiciones_union(&mut self, nueva: &TablaTexto, visibles: &[&TablaTexto], con_on: bool) {
        let Some(nc) = resolver(self.cat, nueva) else {
            return;
        };
        let n = self.d.citar_si_hace_falta(nueva.visible());
        for o in visibles {
            if std::ptr::eq(*o, nueva) || o.visible() == nueva.visible() {
                continue;
            }
            let Some(oc) = resolver(self.cat, o) else {
                continue;
            };
            let q = self.d.citar_si_hace_falta(o.visible());
            for (origen, f) in self.cat.foraneas_entre(&nc.tabla, &oc.tabla) {
                let cond = if *origen == nc.tabla {
                    parejas(self.d, &n, &f.columnas, &q, &f.columnas_destino)
                } else {
                    parejas(self.d, &n, &f.columnas_destino, &q, &f.columnas)
                };
                let ins = if con_on { format!("{} {cond}", self.kw("ON")) } else { cond.clone() };
                let clave = if con_on { "on" } else { o.visible() };
                self.anadir(TipoSugerencia::Union, clave, ins.clone(), ins, Some("clave foránea".into()), None, 450);
            }
        }
    }

    /// Columnas de una tabla.
    fn columnas_de(&mut self, t: &TablaCat, sufijo: Option<&str>, base: i32) {
        for c in &t.columnas {
            let mut ins = self.nombre(&c.nombre);
            if let Some(s) = sufijo {
                ins.push_str(s);
            }
            let base = if c.en_clave_primaria { base + 2 } else { base };
            self.anadir(TipoSugerencia::Columna, &c.nombre, c.nombre.clone(), ins, Some(c.tipo.clone()), Some(documentacion_columna(t, c)), base);
        }
    }

    /// Columnas de todas las tablas visibles, calificadas si el nombre se
    /// repite; más los alias.
    fn columnas_consulta(&mut self, visibles: &[&TablaTexto], base: i32) {
        let resueltas: Vec<(&TablaTexto, &TablaCat)> =
            visibles.iter().filter_map(|t| resolver(self.cat, t).map(|c| (*t, c))).collect();
        if resueltas.is_empty() && visibles.is_empty() {
            // Sin FROM todavía: con un prefijo de dos letras o más, busca en
            // todas las columnas del catálogo.
            if self.prefijo.chars().count() >= 2 {
                let mut n = 0;
                for t in &self.cat.tablas {
                    for c in &t.columnas {
                        if n > 400 {
                            return;
                        }
                        let etiqueta = format!("{}.{}", t.tabla.nombre, c.nombre);
                        let ins = format!("{}.{}", self.nombre(&t.tabla.nombre), self.nombre(&c.nombre));
                        let antes = self.sug.len();
                        self.anadir(TipoSugerencia::Columna, &c.nombre, etiqueta, ins, Some(c.tipo.clone()), Some(documentacion_columna(t, c)), base - 100);
                        n += self.sug.len() - antes;
                    }
                }
            }
            return;
        }
        let mut cuentas: HashMap<String, usize> = HashMap::new();
        for (_, t) in &resueltas {
            for c in &t.columnas {
                *cuentas.entry(c.nombre.to_lowercase()).or_default() += 1;
            }
        }
        let varias = resueltas.len() > 1;
        for (tt, t) in &resueltas {
            let vis = self.d.citar_si_hace_falta(tt.visible());
            for c in &t.columnas {
                let repetida = cuentas.get(&c.nombre.to_lowercase()).copied().unwrap_or(0) > 1;
                let (etiqueta, ins) = if repetida {
                    (format!("{}.{}", tt.visible(), c.nombre), format!("{vis}.{}", self.nombre(&c.nombre)))
                } else {
                    (c.nombre.clone(), self.nombre(&c.nombre))
                };
                let detalle = if varias { format!("{} · {}", c.tipo, tt.visible()) } else { c.tipo.clone() };
                self.anadir(TipoSugerencia::Columna, &c.nombre, etiqueta, ins, Some(detalle), Some(documentacion_columna(t, c)), base);
            }
        }
        for tt in visibles {
            if let Some(al) = &tt.alias {
                let ins = format!("{}.", self.d.citar_si_hace_falta(al));
                self.anadir(TipoSugerencia::Alias, al, al.clone(), ins, Some(tt.partes.join(".")), None, base - 50);
            }
        }
    }

    fn funciones(&mut self, agregados_primero: bool) {
        for f in self.d.funciones() {
            let nombre = if self.op.mayusculas { f.nombre.to_string() } else { f.nombre.to_lowercase() };
            let ins = if !f.firma.contains('(') {
                nombre.clone()
            } else if f.nombre.eq_ignore_ascii_case("COUNT") {
                format!("{nombre}(${{1:*}})")
            } else if f.familia == FamiliaFuncion::Ventana && f.firma.contains("()") {
                format!("{nombre}() {} (${{1:{} }})", self.kw("OVER"), self.kw("ORDER BY"))
            } else {
                format!("{nombre}(${{1}})")
            };
            let base = if agregados_primero && f.familia == FamiliaFuncion::Agregado { 140 } else { 120 };
            self.anadir(TipoSugerencia::Funcion, f.nombre, nombre, ins, Some(f.firma.to_string()), Some(f.descripcion.to_string()), base);
        }
    }

    /// Sugerencias dentro de una expresión (WHERE, ON, HAVING…).
    fn expresion(&mut self, p1: &TokenSql, visibles: &[&TablaTexto], cl: Clausula) {
        if termina_expresion(p1) {
            let mut claves: Vec<&str> = match cl {
                Clausula::Order => {
                    let mut v = vec!["ASC", "DESC"];
                    if matches!(self.d, Dialecto::Postgres | Dialecto::Sqlite) {
                        v.extend(["NULLS FIRST", "NULLS LAST"]);
                    }
                    v
                }
                Clausula::Group => {
                    let mut v = vec!["HAVING", "ORDER BY"];
                    if matches!(self.d, Dialecto::MySql | Dialecto::MariaDb) {
                        v.push("WITH ROLLUP");
                    }
                    v
                }
                _ => vec!["AND", "OR", "IS NULL", "IS NOT NULL", "LIKE", "NOT LIKE", "IN", "NOT IN", "BETWEEN"],
            };
            if self.d == Dialecto::Postgres && !matches!(cl, Clausula::Order | Clausula::Group) {
                claves.push("ILIKE");
            }
            self.claves(&claves, 300);
            let mut despues: Vec<&str> = match cl {
                Clausula::Where | Clausula::On(_) => vec!["GROUP BY", "ORDER BY"],
                Clausula::Having => vec!["ORDER BY"],
                _ => vec![],
            };
            if matches!(cl, Clausula::Where | Clausula::On(_) | Clausula::Having | Clausula::Order | Clausula::Group) {
                if self.d == Dialecto::SqlServer {
                    if cl == Clausula::Order {
                        despues.push("OFFSET");
                    }
                } else {
                    despues.push("LIMIT");
                }
            }
            if let Clausula::On(_) = cl {
                despues.extend(["JOIN", "LEFT JOIN", "INNER JOIN", "WHERE"]);
            }
            self.claves(&despues, 240);
            return;
        }
        self.columnas_consulta(visibles, 250);
        self.funciones(matches!(cl, Clausula::Having | Clausula::Order));
        self.claves(&["NOT", "EXISTS", "CASE", "NULL", "TRUE", "FALSE", "CAST"], 60);
    }
}

/// Condición de igualdad por parejas de columnas unidas con AND.
fn parejas(d: Dialecto, a: &str, ca: &[String], b: &str, cb: &[String]) -> String {
    ca.iter()
        .zip(cb)
        .map(|(x, y)| format!("{a}.{} = {b}.{}", d.citar_si_hace_falta(x), d.citar_si_hace_falta(y)))
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn documentacion_tabla(t: &TablaCat) -> String {
    let mut s = String::new();
    if let Some(c) = &t.comentario {
        s.push_str(c);
        s.push_str("\n\n");
    }
    let pk = t.clave_primaria();
    if !pk.is_empty() {
        s.push_str(&format!("Clave primaria: {}\n", pk.join(", ")));
    }
    s.push_str(&format!("{} columnas", t.columnas.len()));
    for f in &t.foraneas {
        s.push_str(&format!("\n{} → {}({})", f.columnas.join(", "), f.destino.nombre, f.columnas_destino.join(", ")));
    }
    s
}

fn documentacion_columna(t: &TablaCat, c: &ColumnaCat) -> String {
    let mut partes = vec![format!("{}.{} · {}", t.tabla.nombre, c.nombre, c.tipo)];
    if c.en_clave_primaria {
        partes.push("Clave primaria".into());
    }
    for f in &t.foraneas {
        if let Some(i) = f.columnas.iter().position(|x| x == &c.nombre) {
            partes.push(format!("Clave foránea → {}({})", f.destino.nombre, f.columnas_destino.get(i).cloned().unwrap_or_default()));
        }
    }
    partes.push(if c.nulable { "Admite NULL".into() } else { "Obligatoria (NOT NULL)".into() });
    if let Some(com) = &c.comentario {
        partes.push(com.clone());
    }
    partes.join("\n")
}

/// Número con separador de miles a la española (1.200).
pub(crate) fn miles(n: u64) -> String {
    let s = n.to_string();
    let mut r = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            r.push('.');
        }
        r.push(ch);
    }
    r
}

/// Puntuación de una coincidencia (o `None` si no encaja): prefijo exacto >
/// prefijo sin mayúsculas > inicio de palabra (`cli` en `id_cliente`) >
/// subsecuencia (`cid` en `cliente_id`).
pub(crate) fn puntuar(prefijo: &str, candidato: &str, difusa: bool) -> Option<i32> {
    if prefijo.is_empty() {
        return Some(0);
    }
    let penal = (candidato.len() as i32 / 4).min(40);
    if candidato.starts_with(prefijo) {
        return Some(if candidato.len() == prefijo.len() { 1100 } else { 1000 - penal });
    }
    if empieza_sin_mayusculas(candidato, prefijo) {
        return Some(if candidato.chars().count() == prefijo.chars().count() { 1050 } else { 900 - penal });
    }
    // Inicio de una de las palabras (tras _ o espacio).
    for (i, ch) in candidato.char_indices() {
        if i > 0 && (ch == '_' || ch == ' ' || ch == '.') {
            let resto = &candidato[i + ch.len_utf8()..];
            if empieza_sin_mayusculas(resto, prefijo) {
                return Some(600 - penal);
            }
        }
    }
    if !difusa {
        return None;
    }
    // Subsecuencia que empieza por la primera letra.
    let mut cand = candidato.chars().flat_map(char::to_lowercase);
    let mut huecos = 0i32;
    let mut primera = true;
    for p in prefijo.chars().flat_map(char::to_lowercase) {
        let mut encontrado = false;
        for c in cand.by_ref() {
            if c == p {
                encontrado = true;
                break;
            }
            if primera {
                return None;
            }
            huecos += 1;
        }
        if !encontrado {
            return None;
        }
        primera = false;
    }
    Some((300 - huecos * 5 - penal).max(100))
}

fn empieza_sin_mayusculas(texto: &str, prefijo: &str) -> bool {
    if texto.is_ascii() && prefijo.is_ascii() {
        return texto.len() >= prefijo.len() && texto.as_bytes()[..prefijo.len()].eq_ignore_ascii_case(prefijo.as_bytes());
    }
    let mut t = texto.chars().flat_map(char::to_lowercase);
    prefijo.chars().flat_map(char::to_lowercase).all(|p| t.next() == Some(p))
}

/// Alias corto y único para una tabla (`pedidos` → `p`, `lineas_pedido` →
/// `lp`), evitando los que ya existen.
pub fn alias_para(tabla: &str, existentes: &[String]) -> String {
    let base: String = tabla
        .split(|c: char| c == '_' || c == ' ' || c == '-')
        .filter_map(|p| p.chars().next())
        .flat_map(char::to_lowercase)
        .collect();
    let base = if base.is_empty() { "t".to_string() } else { base };
    if !existentes.iter().any(|e| e.eq_ignore_ascii_case(&base)) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}{n}"))
        .find(|a| !existentes.iter().any(|e| e.eq_ignore_ascii_case(a)))
        .unwrap_or(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogo::ejemplo;
    use crate::{ForaneaCat, TablaCat};

    fn etiquetas(c: &Completado) -> Vec<&str> {
        c.sugerencias.iter().map(|s| s.etiqueta.as_str()).collect()
    }

    /// Completa con el cursor donde está la barra `|`.
    fn en(cat: &Catalogo, sql: &str) -> Completado {
        let cursor = sql.find('|').unwrap();
        let texto = sql.replacen('|', "", 1);
        completar(cat, &texto, cursor, &OpcionesCompletado::default())
    }

    fn col(n: &str, t: &str, pk: bool) -> ColumnaCat {
        ColumnaCat { nombre: n.into(), tipo: t.into(), nulable: !pk, en_clave_primaria: pk, comentario: None }
    }

    /// Tienda con líneas de pedido y productos en otro esquema.
    fn tienda_completa() -> Catalogo {
        let mut c = ejemplo::tienda();
        let pedidos = RefTabla::new(Some("public"), "pedidos");
        let productos = RefTabla::new(Some("almacen"), "productos");
        c.esquemas.push("almacen".into());
        c.tablas.push(TablaCat {
            tabla: RefTabla::new(Some("public"), "lineas_pedido"),
            tipo: TipoTablaCat::Tabla,
            columnas: vec![col("pedido_id", "int4", true), col("producto_id", "int4", true), col("cantidad", "int4", false)],
            foraneas: vec![
                ForaneaCat { nombre: None, columnas: vec!["pedido_id".into()], destino: pedidos, columnas_destino: vec!["id".into()] },
                ForaneaCat { nombre: None, columnas: vec!["producto_id".into()], destino: productos.clone(), columnas_destino: vec!["id".into()] },
            ],
            filas_aprox: None,
            comentario: Some("Detalle de cada pedido".into()),
        });
        c.tablas.push(TablaCat {
            tabla: productos,
            tipo: TipoTablaCat::Tabla,
            columnas: vec![col("id", "int4", true), col("nombre", "text", false), col("precio", "numeric", false)],
            foraneas: vec![],
            filas_aprox: Some(300),
            comentario: None,
        });
        c.tablas.push(TablaCat {
            tabla: RefTabla::new(Some("public"), "resumen_ventas"),
            tipo: TipoTablaCat::Vista,
            columnas: vec![col("pais", "text", false), col("total", "numeric", false)],
            foraneas: vec![],
            filas_aprox: None,
            comentario: None,
        });
        c
    }

    #[test]
    fn inicio_de_sentencia() {
        let c = en(&ejemplo::tienda(), "|");
        assert_eq!(c.contexto, Contexto::InicioSentencia);
        assert!(etiquetas(&c).contains(&"SELECT"));
        assert!(c.sugerencias.iter().any(|s| s.tipo == TipoSugerencia::Plantilla && s.etiqueta == "sel"));
        let c = en(&ejemplo::tienda(), "SELECT 1;\nsel|");
        assert_eq!(c.contexto, Contexto::InicioSentencia);
        assert_eq!(c.prefijo, "sel");
        let primeras: Vec<&str> = etiquetas(&c).into_iter().take(2).collect();
        assert!(primeras.contains(&"SELECT") && primeras.contains(&"sel"), "{primeras:?}");
        assert_eq!(c.reemplazar, 10..13);
    }

    #[test]
    fn tablas_tras_from_con_alias() {
        let cat = tienda_completa();
        let c = en(&cat, "SELECT * FROM |");
        assert_eq!(c.contexto, Contexto::NombreTabla);
        let e = etiquetas(&c);
        assert!(e.contains(&"clientes") && e.contains(&"pedidos") && e.contains(&"almacen.productos"));
        assert!(e.contains(&"almacen"), "esquemas: {e:?}");
        // Las del esquema por defecto primero.
        let pos = |x: &str| e.iter().position(|y| *y == x).unwrap();
        assert!(pos("clientes") < pos("almacen.productos"));
        let ped = c.sugerencias.iter().find(|s| s.etiqueta == "pedidos").unwrap();
        assert_eq!(ped.insertar, "pedidos p");
        assert!(ped.detalle.as_deref().unwrap().contains("2.500.000"));
        let prod = c.sugerencias.iter().find(|s| s.etiqueta == "almacen.productos").unwrap();
        assert_eq!(prod.insertar, "almacen.productos p");
        // Con prefijo y sin distinguir mayúsculas.
        let c = en(&cat, "select * from PED|");
        assert_eq!(c.sugerencias[0].etiqueta, "pedidos");
        assert_eq!(c.prefijo, "PED");
        // Alias que no choca con los que ya hay.
        let c = en(&cat, "SELECT * FROM pedidos p, |");
        let prod = c.sugerencias.iter().find(|s| s.etiqueta == "almacen.productos").unwrap();
        assert_eq!(prod.insertar, "almacen.productos p2");
        // Esquema calificado.
        let c = en(&cat, "SELECT * FROM almacen.|");
        assert_eq!(etiquetas(&c), vec!["productos"]);
    }

    #[test]
    fn columnas_tras_alias() {
        let cat = tienda_completa();
        let c = en(&cat, "SELECT p.| FROM pedidos p");
        assert_eq!(c.contexto, Contexto::ColumnasDe { tabla: RefTabla::new(Some("public"), "pedidos") });
        let e = etiquetas(&c);
        assert_eq!(e.len(), 3);
        let fk = c.sugerencias.iter().find(|s| s.etiqueta == "cliente_id").unwrap();
        assert!(fk.documentacion.as_deref().unwrap().contains("Clave foránea → clientes(id)"));
        assert_eq!(fk.detalle.as_deref(), Some("int4"));
        let c = en(&cat, "SELECT p.to| FROM pedidos p");
        assert_eq!(etiquetas(&c)[0], "total");
        assert_eq!(c.prefijo, "to");
        // Por nombre de tabla aunque no esté en la consulta todavía.
        let c = en(&cat, "SELECT clientes.|");
        assert!(etiquetas(&c).contains(&"pais"));
    }

    #[test]
    fn uniones_por_clave_foranea() {
        let cat = tienda_completa();
        let c = en(&cat, "SELECT * FROM clientes c JOIN |");
        assert_eq!(c.contexto, Contexto::TrasJoin { tabla_nueva: None });
        assert_eq!(c.sugerencias[0].tipo, TipoSugerencia::Union);
        assert_eq!(c.sugerencias[0].insertar, "pedidos p ON p.cliente_id = c.id");
        // En el otro sentido.
        let c = en(&cat, "SELECT * FROM lineas_pedido lp JOIN |");
        let u: Vec<&str> = c.sugerencias.iter().filter(|s| s.tipo == TipoSugerencia::Union).map(|s| s.insertar.as_str()).collect();
        assert!(u.contains(&"pedidos p ON p.id = lp.pedido_id"), "{u:?}");
        assert!(u.contains(&"almacen.productos p ON p.id = lp.producto_id"), "{u:?}");
        // Tras «JOIN tabla alias» sin ON.
        let c = en(&cat, "SELECT * FROM clientes c JOIN pedidos p |");
        assert_eq!(c.contexto, Contexto::TrasJoin { tabla_nueva: Some(RefTabla::new(Some("public"), "pedidos")) });
        assert_eq!(c.sugerencias[0].insertar, "ON p.cliente_id = c.id");
        // Tras ON.
        let c = en(&cat, "SELECT * FROM clientes c JOIN pedidos p ON |");
        assert_eq!(c.sugerencias[0].insertar, "p.cliente_id = c.id");
    }

    #[test]
    fn columnas_en_expresiones() {
        let cat = tienda_completa();
        let c = en(&cat, "SELECT * FROM clientes c JOIN pedidos p ON p.cliente_id = c.id WHERE |");
        assert_eq!(c.contexto, Contexto::Expresion);
        let e = etiquetas(&c);
        // «id» está en las dos: se califica; «pais» no.
        assert!(e.contains(&"c.id") && e.contains(&"p.id") && e.contains(&"pais") && e.contains(&"total"), "{e:?}");
        assert!(!e.contains(&"id"));
        assert!(c.sugerencias.iter().any(|s| s.tipo == TipoSugerencia::Funcion && s.etiqueta == "COUNT"));
        // Difusa: «cid» → cliente_id.
        let c = en(&cat, "SELECT * FROM pedidos WHERE cid|");
        assert_eq!(etiquetas(&c)[0], "cliente_id");
        // Tras una expresión: operadores y cláusulas.
        let c = en(&cat, "SELECT * FROM pedidos WHERE total |");
        let e = etiquetas(&c);
        assert!(e.contains(&"AND") && e.contains(&"IS NULL") && e.contains(&"ORDER BY") && e.contains(&"ILIKE"), "{e:?}");
        assert!(!e.contains(&"total"));
        // Lista de selección antes del FROM.
        let c = en(&cat, "SELECT | FROM pedidos");
        assert_eq!(c.contexto, Contexto::ListaSeleccion);
        assert!(etiquetas(&c).contains(&"total"));
        let c = en(&cat, "SELECT total | FROM pedidos");
        assert_eq!(c.sugerencias[0].etiqueta, "FROM");
        let c = en(&cat, "SELECT * FROM pedidos ORDER BY total |");
        assert!(etiquetas(&c).contains(&"DESC"));
        let c = en(&cat, "SELECT * FROM pedidos |");
        assert!(etiquetas(&c).contains(&"WHERE"));
    }

    #[test]
    fn dml() {
        let cat = tienda_completa();
        let c = en(&cat, "UPDATE pedidos SET |");
        assert_eq!(c.contexto, Contexto::ColumnasDe { tabla: RefTabla::new(Some("public"), "pedidos") });
        assert!(c.sugerencias.iter().any(|s| s.insertar == "total = "));
        let c = en(&cat, "UPDATE pedidos SET total = |");
        assert_eq!(c.contexto, Contexto::Expresion);
        let c = en(&cat, "INSERT INTO clientes (|");
        assert_eq!(c.contexto, Contexto::ColumnasDe { tabla: RefTabla::new(Some("public"), "clientes") });
        assert_eq!(etiquetas(&c).len(), 3);
        let c = en(&cat, "INSERT INTO |");
        assert_eq!(c.contexto, Contexto::NombreTabla);
        assert!(c.sugerencias.iter().all(|s| !s.insertar.contains(' ') || s.tipo == TipoSugerencia::Esquema));
        let c = en(&cat, "DELETE |");
        assert_eq!(etiquetas(&c), vec!["FROM"]);
        let c = en(&cat, "DELETE FROM pedidos WHERE |");
        assert!(etiquetas(&c).contains(&"total"));
    }

    #[test]
    fn subconsultas_y_ambitos() {
        let cat = tienda_completa();
        let sql = "SELECT * FROM clientes c WHERE c.id IN (SELECT | FROM pedidos p)";
        let c = en(&cat, sql);
        let e = etiquetas(&c);
        // Dentro ve pedidos y clientes (correlación).
        assert!(e.contains(&"total") && e.contains(&"pais"), "{e:?}");
        let sql = "SELECT | FROM clientes c WHERE c.id IN (SELECT cliente_id FROM pedidos p)";
        let e: Vec<String> = en(&cat, sql).sugerencias.into_iter().map(|s| s.etiqueta).collect();
        assert!(e.contains(&"pais".to_string()) && !e.contains(&"total".to_string()), "{e:?}");
    }

    #[test]
    fn texto_comentarios_y_citados() {
        let cat = tienda_completa();
        assert!(en(&cat, "SELECT * FROM pedidos WHERE x = 'ab|c'").sugerencias.is_empty());
        assert!(en(&cat, "SELECT * FROM pedidos -- comen|").sugerencias.is_empty());
        assert!(en(&cat, "SELECT * FROM pedidos WHERE x = 'sin cerrar|").sugerencias.is_empty());
        let c = en(&cat, "SELECT * FROM \"ped|");
        assert_eq!(c.prefijo, "ped");
        assert_eq!(c.sugerencias[0].insertar, "\"pedidos\" p");
        assert_eq!(c.reemplazar, 14..18);
    }

    #[test]
    fn sql_incorrecto_no_falla() {
        let cat = tienda_completa();
        for sql in [
            "SELECT ((( FROM WHERE |",
            "SELEC * FRM pedidos p WHERE p.|",
            ")))) |",
            "SELECT * FROM pedidos p JOIN JOIN ON ON |",
            "UPDATE SET |",
            "INSERT INTO (|",
            "WITH x AS (SELECT |",
            "SELECT 'a' || \"b|",
            "SELECT [col|",
            "|;;;;",
            "SELECT * FROM t WHERE a = 1;\n;|",
        ] {
            let c = en(&cat, sql);
            assert!(c.reemplazar.end <= sql.len() && c.reemplazar.start <= c.reemplazar.end, "{sql}");
        }
        // En SQL Server con corchetes.
        let mut cat2 = tienda_completa();
        cat2.dialecto = Dialecto::SqlServer;
        let c = en(&cat2, "SELECT * FROM [ped|");
        assert_eq!(c.sugerencias[0].insertar, "[pedidos] p");
    }

    #[test]
    fn tablas_de_la_consulta_resueltas() {
        let cat = tienda_completa();
        let sql = "SELECT * FROM clientes c JOIN lineas_pedido USING (x), productos pr; SELECT 1";
        let v = tablas_de_la_consulta(&cat, sql, 5);
        assert_eq!(v.len(), 3);
        assert_eq!(v[0], TablaEnConsulta { tabla: RefTabla::new(Some("public"), "clientes"), alias: Some("c".into()) });
        assert_eq!(v[2].tabla, RefTabla::new(Some("almacen"), "productos"));
        assert!(tablas_de_la_consulta(&cat, sql, sql.len()).is_empty());
    }

    #[test]
    fn puntuaciones() {
        assert!(puntuar("cli", "clientes", true) > puntuar("cli", "Clientes", true));
        assert!(puntuar("cli", "Clientes", true) > puntuar("cli", "id_cliente", true));
        assert!(puntuar("cli", "id_cliente", true) > puntuar("cid", "cliente_id", true));
        assert!(puntuar("cid", "cliente_id", true).is_some());
        assert!(puntuar("cid", "cliente_id", false).is_none());
        assert!(puntuar("xyz", "cliente_id", true).is_none());
        assert!(puntuar("añ", "Año", true).is_some());
        assert_eq!(miles(2_500_000), "2.500.000");
        assert_eq!(miles(999), "999");
    }

    #[test]
    fn propiedad_nunca_falla() {
        use crate::lexico::pruebas::Azar;
        let piezas = [
            "SELECT ", "* ", "FROM ", "clientes ", "c", ".", "p.", "JOIN ", "pedidos ", "ON ", "WHERE ", "= ", "'", "\"",
            "(", ")", ",", ";", "\n", "GO\n", "ñ", "€", "--", "/*", "UPDATE ", "SET ", "INSERT INTO ", "VALUES ", "`", "[",
            "$$", "almacen.", "id ", "GROUP BY ", "ORDER BY ",
        ];
        let mut az = Azar::new(17);
        for d in Dialecto::TODOS {
            let mut cat = tienda_completa();
            cat.dialecto = d;
            for _ in 0..400 {
                let mut s = String::new();
                for _ in 0..az.hasta(14) {
                    s.push_str(az.elegir(&piezas));
                }
                let limites: Vec<usize> = (0..=s.len()).filter(|&i| s.is_char_boundary(i)).collect();
                let cursor = az.elegir(&limites);
                let c = completar(&cat, &s, cursor, &OpcionesCompletado::default());
                assert!(c.reemplazar.start <= c.reemplazar.end && c.reemplazar.end <= s.len(), "{d}: {s:?} {cursor}");
                assert!(s.is_char_boundary(c.reemplazar.start));
                assert!(c.sugerencias.len() <= 200);
                let _ = tablas_de_la_consulta(&cat, &s, cursor);
                let _ = crate::constructor::desde_sql(d, &s, Some(&cat));
                let _ = crate::explicacion::explicar(d, &s, Some(&cat));
                let _ = crate::validacion::clasificar(d, &s);
                let _ = crate::formato::formatear(d, &s, &Default::default());
                let _ = crate::formato::en_una_linea(d, &s);
            }
        }
    }

    #[test]
    fn alias_cortos_y_unicos() {
        assert_eq!(alias_para("pedidos", &[]), "p");
        assert_eq!(alias_para("lineas_pedido", &[]), "lp");
        assert_eq!(alias_para("productos", &["p".into()]), "p2");
    }

    /// Catálogo grande: 5000 tablas de 21 columnas con claves foráneas.
    fn catalogo_grande() -> Catalogo {
        let mut c = Catalogo::vacio(Dialecto::Postgres);
        c.esquema_por_defecto = Some("public".into());
        c.esquemas = vec!["public".into(), "historico".into()];
        for i in 0..5000 {
            let esquema = if i % 10 == 0 { "historico" } else { "public" };
            let mut columnas = vec![col("id", "int8", true)];
            for j in 0..19 {
                columnas.push(col(&format!("campo_{j}_tabla_{i}"), "varchar(80)", false));
            }
            columnas.push(col("anterior_id", "int8", false));
            let foraneas = if i > 0 {
                vec![ForaneaCat {
                    nombre: None,
                    columnas: vec!["anterior_id".into()],
                    destino: RefTabla::new(Some("public"), &format!("tabla_{}", i - 1)),
                    columnas_destino: vec!["id".into()],
                }]
            } else {
                vec![]
            };
            c.tablas.push(TablaCat {
                tabla: RefTabla::new(Some(esquema), &format!("tabla_{i}")),
                tipo: TipoTablaCat::Tabla,
                columnas,
                foraneas,
                filas_aprox: Some(i as u64 * 100),
                comentario: None,
            });
        }
        c
    }

    #[test]
    fn rapido_con_5000_tablas() {
        let cat = catalogo_grande();
        let casos = [
            "SELECT * FROM |",
            "SELECT * FROM ta|",
            "SELECT * FROM tabla_5 t JOIN |",
            "SELECT * FROM tabla_5 a JOIN tabla_6 b ON |",
            "SELECT | FROM tabla_1 a, tabla_2 b, tabla_3 c",
            "SELECT * FROM tabla_1 a WHERE a.|",
            "SELECT campo_3|",
            "|",
        ];
        // Calentamiento (tablas estáticas de funciones).
        for c in casos {
            en(&cat, c);
        }
        for caso in casos {
            let n = 20;
            let t = std::time::Instant::now();
            let mut total = 0;
            for _ in 0..n {
                total += en(&cat, caso).sugerencias.len();
            }
            let media = t.elapsed() / n;
            println!("completar {caso:?}: {media:?}");
            assert!(total > 0, "{caso}");
            // En compilación de pruebas (sin optimizar) hay margen; con
            // --release queda muy por debajo de 5 ms.
            let limite = if cfg!(debug_assertions) { 60 } else { 5 };
            assert!(media.as_millis() < limite, "{caso}: {media:?}");
        }
        let c = en(&cat, "SELECT * FROM tabla_5 t JOIN |");
        assert_eq!(c.sugerencias[0].tipo, TipoSugerencia::Union);
    }
}
