//! Análisis tolerante de una sentencia sobre sus tokens (sin AST).
//!
//! Lo usan el autocompletado (la sentencia casi nunca está completa
//! mientras se escribe) y la validación (para encontrar cláusulas y puntos
//! donde insertar arreglos). Reconoce:
//!
//! * la profundidad de paréntesis de cada token;
//! * los ámbitos de consulta (la sentencia y cada subconsulta entre
//!   paréntesis que empieza por SELECT, WITH o VALUES);
//! * las tablas que se mencionan tras FROM, JOIN, UPDATE, INTO, TABLE y
//!   USING, con su alias;
//! * los nombres de las CTE (`WITH nombre AS (…)`).

use crate::lexico::{ClaseToken, TokenSql, tokenizar_tolerante};
use crate::{Dialecto, Rango};

/// Ámbito de consulta.
#[derive(Debug, Clone)]
pub(crate) struct Ambito {
    pub padre: Option<usize>,
    /// Bytes que abarca dentro del texto analizado (sin los paréntesis).
    pub rango: Rango,
    /// Profundidad de paréntesis de los tokens que están directamente en
    /// este ámbito.
    pub prof: u32,
}

/// Tabla mencionada en el texto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TablaTexto {
    /// Partes del nombre (`esquema.tabla` → dos partes; `bd.esquema.tabla`
    /// en SQL Server → tres).
    pub partes: Vec<String>,
    pub alias: Option<String>,
    pub ambito: usize,
    /// Rango del nombre en el texto.
    pub rango: Rango,
    /// Índice (en `sig`) de la palabra que la introduce (FROM, JOIN…).
    pub introductor: usize,
}

impl TablaTexto {
    pub fn nombre(&self) -> &str {
        self.partes.last().map(String::as_str).unwrap_or("")
    }

    pub fn esquema(&self) -> Option<&str> {
        if self.partes.len() >= 2 { Some(self.partes[self.partes.len() - 2].as_str()) } else { None }
    }

    /// Base de un nombre de tres partes (`base.esquema.tabla`).
    pub fn base(&self) -> Option<&str> {
        if self.partes.len() >= 3 { Some(self.partes[self.partes.len() - 3].as_str()) } else { None }
    }

    /// Nombre con el que se la nombra en las expresiones: el alias o el
    /// nombre.
    pub fn visible(&self) -> &str {
        self.alias.as_deref().unwrap_or_else(|| self.nombre())
    }
}

/// Resultado del análisis.
pub(crate) struct Analisis {
    pub toks: Vec<TokenSql>,
    /// Índices (en `toks`) de los tokens significativos (sin espacios ni
    /// comentarios).
    pub sig: Vec<usize>,
    /// Profundidad de paréntesis de cada token significativo (un `(` y su
    /// `)` tienen la profundidad de fuera).
    pub prof: Vec<u32>,
    /// Ámbito de cada token significativo.
    pub ambito_de: Vec<usize>,
    pub ambitos: Vec<Ambito>,
    pub tablas: Vec<TablaTexto>,
    pub ctes: Vec<String>,
}

/// Palabras que no pueden ser alias ni nombres de tabla porque continúan la
/// sentencia.
const NO_ALIAS: &[&str] = &[
    "WHERE", "JOIN", "INNER", "LEFT", "RIGHT", "FULL", "CROSS", "NATURAL", "OUTER", "ON", "USING", "GROUP", "ORDER",
    "LIMIT", "HAVING", "UNION", "EXCEPT", "INTERSECT", "MINUS", "SET", "VALUES", "WINDOW", "OFFSET", "FETCH", "FOR",
    "RETURNING", "SELECT", "WITH", "OUTPUT", "LATERAL", "APPLY", "STRAIGHT_JOIN", "USE", "FORCE", "IGNORE",
    "PARTITION", "TABLESAMPLE", "DEFAULT", "QUALIFY", "INTO", "FROM", "AS", "LOCK", "PIVOT", "UNPIVOT", "OPTION",
    "TOP", "WHEN", "THEN", "ELSE", "END", "AND", "OR", "NOT", "IN", "IS", "BEGIN", "COMMIT", "ROLLBACK", "DO",
    "KEY", "BY", "ASC", "DESC", "LIKE", "BETWEEN", "EXISTS", "SEMI", "ANTI", "INDEXED", "CONFLICT", "MATCHED",
    "ONLY", "DUPLICATE", "PROCEDURE", "OVERRIDING", "SELECT", "INSERT", "UPDATE", "DELETE", "MERGE", "GO",
];

pub(crate) fn es_no_alias(t: &TokenSql) -> bool {
    t.clase != ClaseToken::IdentificadorCitado && NO_ALIAS.iter().any(|p| t.valor.eq_ignore_ascii_case(p))
}

impl Analisis {
    pub fn new(d: Dialecto, texto: &str) -> Analisis {
        Self::con_tokens(d, tokenizar_tolerante(d, texto), texto.len())
    }

    pub fn con_tokens(_d: Dialecto, toks: Vec<TokenSql>, largo: usize) -> Analisis {
        let sig: Vec<usize> = (0..toks.len()).filter(|&i| !toks[i].es_relleno()).collect();
        let mut prof = Vec::with_capacity(sig.len());
        let mut ambito_de = Vec::with_capacity(sig.len());
        let mut ambitos = vec![Ambito { padre: None, rango: 0..largo, prof: 0 }];
        // Pila de paréntesis abiertos: (abre ámbito nuevo, ámbito anterior).
        let mut pila: Vec<(bool, usize)> = Vec::new();
        let mut actual = 0usize;
        let mut p = 0u32;
        for (k, &i) in sig.iter().enumerate() {
            let t = &toks[i];
            if t.es_signo("(") {
                prof.push(p);
                ambito_de.push(actual);
                let siguiente = sig.get(k + 1).map(|&j| &toks[j]);
                let nuevo = siguiente.is_some_and(|s| s.es("SELECT") || s.es("WITH") || s.es("VALUES"));
                pila.push((nuevo, actual));
                p += 1;
                if nuevo {
                    ambitos.push(Ambito { padre: Some(actual), rango: t.rango.end..largo, prof: p });
                    actual = ambitos.len() - 1;
                }
            } else if t.es_signo(")") {
                if let Some((nuevo, anterior)) = pila.pop() {
                    p -= 1;
                    if nuevo {
                        ambitos[actual].rango.end = t.rango.start;
                        actual = anterior;
                    }
                }
                prof.push(p);
                ambito_de.push(actual);
            } else {
                prof.push(p);
                ambito_de.push(actual);
            }
        }
        let mut a = Analisis { toks, sig, prof, ambito_de, ambitos, tablas: Vec::new(), ctes: Vec::new() };
        a.buscar_tablas();
        a
    }

    /// Token significativo `k`.
    pub fn t(&self, k: usize) -> &TokenSql {
        &self.toks[self.sig[k]]
    }

    /// ¿El token significativo `k` es la palabra `p`?
    pub fn es(&self, k: usize, p: &str) -> bool {
        k < self.sig.len() && self.t(k).es(p)
    }

    /// Primera palabra de la sentencia (en mayúsculas).
    pub fn primera(&self) -> String {
        self.sig.first().map(|&i| self.toks[i].valor.to_ascii_uppercase()).unwrap_or_default()
    }

    /// Índice del `)` que cierra el `(` de `k` (o el último token si no se
    /// cierra).
    pub fn cierre(&self, k: usize) -> usize {
        let p = self.prof[k];
        (k + 1..self.sig.len()).find(|&j| self.prof[j] == p && self.t(j).es_signo(")")).unwrap_or(self.sig.len() - 1)
    }

    /// Ámbito más interno que contiene el byte `pos`.
    pub fn ambito_en(&self, pos: usize) -> usize {
        let mut mejor = 0;
        for (i, a) in self.ambitos.iter().enumerate().skip(1) {
            if a.rango.start <= pos && pos <= a.rango.end && a.rango.len() <= self.ambitos[mejor].rango.len() {
                mejor = i;
            }
        }
        mejor
    }

    /// Cadena de ámbitos desde `a` hasta la raíz.
    pub fn cadena(&self, mut a: usize) -> Vec<usize> {
        let mut v = vec![a];
        while let Some(p) = self.ambitos[a].padre {
            v.push(p);
            a = p;
        }
        v
    }

    /// Tablas visibles desde el byte `pos`: las de su ámbito y las de los
    /// ámbitos que lo contienen (subconsultas correlacionadas), sin las CTE.
    pub fn tablas_visibles(&self, pos: usize) -> Vec<&TablaTexto> {
        let cadena = self.cadena(self.ambito_en(pos));
        let mut v: Vec<&TablaTexto> = Vec::new();
        for a in cadena {
            v.extend(self.tablas.iter().filter(|t| t.ambito == a));
        }
        v
    }

    /// ¿La tabla es una CTE de la sentencia?
    pub fn es_cte(&self, t: &TablaTexto) -> bool {
        t.partes.len() == 1 && self.ctes.iter().any(|c| c.eq_ignore_ascii_case(&t.partes[0]))
    }

    /// Lee un nombre `a.b.c` desde `k`. Devuelve las partes, el rango y el
    /// índice siguiente.
    fn nombre_desde(&self, mut k: usize) -> Option<(Vec<String>, Rango, usize)> {
        let t = self.toks.get(*self.sig.get(k)?)?;
        if !t.es_palabra() || es_no_alias(t) {
            return None;
        }
        let inicio = t.rango.start;
        let mut fin = t.rango.end;
        let mut partes = vec![t.valor.clone()];
        k += 1;
        while k + 1 < self.sig.len() && self.t(k).es_signo(".") && self.t(k + 1).es_palabra() {
            partes.push(self.t(k + 1).valor.clone());
            fin = self.t(k + 1).rango.end;
            k += 2;
        }
        Some((partes, inicio..fin, k))
    }

    fn buscar_tablas(&mut self) {
        let primera = self.primera();
        let n = self.sig.len();
        // CTE: WITH [RECURSIVE] nombre [(cols)] AS ( … ), nombre AS ( … )
        for k in 0..n {
            if !self.es(k, "WITH") {
                continue;
            }
            let mut j = k + 1;
            if self.es(j, "RECURSIVE") {
                j += 1;
            }
            while j < n && self.t(j).es_palabra() {
                self.ctes.push(self.t(j).valor.clone());
                j += 1;
                if j < n && self.t(j).es_signo("(") {
                    j = self.cierre(j) + 1;
                }
                if !self.es(j, "AS") {
                    break;
                }
                j += 1;
                if self.es(j, "NOT") {
                    j += 1;
                }
                if self.es(j, "MATERIALIZED") {
                    j += 1;
                }
                if j < n && self.t(j).es_signo("(") {
                    j = self.cierre(j) + 1;
                }
                if j < n && self.t(j).es_signo(",") {
                    j += 1;
                } else {
                    break;
                }
            }
        }
        let mut nuevas = Vec::new();
        // ¿Estamos en la lista de un FROM? Por profundidad de paréntesis.
        let mut en_from: Vec<bool> = vec![false; 1];
        for k in 0..n {
            let t = self.t(k);
            let p = self.prof[k] as usize;
            if en_from.len() <= p + 1 {
                en_from.resize(p + 2, false);
            }
            if t.es_signo("(") {
                en_from[p + 1] = false;
            }
            let previo = if k > 0 { Some(self.t(k - 1)) } else { None };
            let previo_es = |p: &str| previo.is_some_and(|x| x.es(p));
            let lista = t.es("FROM") || (t.es("USING") && matches!(primera.as_str(), "DELETE" | "MERGE"));
            if lista {
                en_from[p] = true;
            } else if t.clase != ClaseToken::IdentificadorCitado
                && ["WHERE", "GROUP", "ORDER", "HAVING", "LIMIT", "UNION", "EXCEPT", "INTERSECT", "SET", "VALUES", "SELECT", "RETURNING", "WINDOW", "OFFSET", "FETCH", "FOR", "OPTION", "QUALIFY"]
                    .iter()
                    .any(|c| t.valor.eq_ignore_ascii_case(c))
            {
                en_from[p] = false;
            }
            let coma = t.es_signo(",") && en_from[p];
            let introduce = lista
                || coma
                || t.es("JOIN")
                || (t.es("UPDATE") && !previo_es("KEY") && !previo_es("FOR") && !previo_es("DO") && !previo_es("THEN"))
                || (t.es("INTO") && matches!(primera.as_str(), "INSERT" | "REPLACE" | "MERGE" | "UPSERT" | "WITH"))
                || (t.es("TABLE")
                    && previo.is_some_and(|x| x.es("TRUNCATE") || x.es("ALTER") || x.es("DROP") || x.es("LOCK")));
            if !introduce {
                continue;
            }
            if t.es("USING") && self.sig.get(k + 1).is_some_and(|&j| self.toks[j].es_signo("(")) {
                continue;
            }
            let mut j = k + 1;
            // IF EXISTS (DROP TABLE IF EXISTS x), ONLY, LATERAL.
            while self.es(j, "ONLY") || self.es(j, "LATERAL") || self.es(j, "IF") || self.es(j, "EXISTS") {
                j += 1;
            }
            // Una tabla derivada `( … )` no se apunta.
            if j < n && self.t(j).es_signo("(") {
                continue;
            }
            let Some((partes, rango, mut j)) = self.nombre_desde(j) else {
                continue;
            };
            let puede_ser_funcion = lista || coma || t.es("JOIN");
            if puede_ser_funcion && j < n && self.t(j).es_signo("(") {
                // Función de tabla (generate_series(…)): no es una tabla.
                continue;
            }
            let mut alias = None;
            let con_as = self.es(j, "AS");
            if con_as {
                j += 1;
            }
            if j < n && self.t(j).es_palabra() && (con_as || !es_no_alias(self.t(j))) {
                alias = Some(self.t(j).valor.clone());
            }
            nuevas.push(TablaTexto { partes, alias, ambito: self.ambito_de[k], rango, introductor: k });
        }
        // `UPDATE p SET … FROM pedidos p` (SQL Server): el destino es un
        // alias de otra tabla.
        let alias: Vec<(usize, String)> =
            nuevas.iter().filter_map(|t| t.alias.clone().map(|a| (t.ambito, a.to_lowercase()))).collect();
        nuevas.retain(|t| {
            !(t.partes.len() == 1
                && t.alias.is_none()
                && alias.iter().any(|(amb, a)| *amb == t.ambito && *a == t.partes[0].to_lowercase()))
        });
        self.tablas = nuevas;
    }

    /// Índices de las palabras clave de cláusula del ámbito `a` (a su
    /// profundidad): (palabra en mayúsculas, índice). `GROUP BY` y `ORDER BY`
    /// se dan como `GROUP` y `ORDER`.
    pub fn clausulas(&self, a: usize) -> Vec<(String, usize)> {
        const CLAUSULAS: &[&str] = &[
            "SELECT", "FROM", "WHERE", "GROUP", "HAVING", "ORDER", "LIMIT", "OFFSET", "FETCH", "UNION", "EXCEPT",
            "INTERSECT", "WINDOW", "QUALIFY", "SET", "VALUES", "RETURNING", "FOR", "OPTION", "OUTPUT", "INTO",
            "UPDATE", "DELETE", "INSERT", "ON", "USING", "JOIN",
        ];
        let p = self.ambitos[a].prof;
        let mut v = Vec::new();
        for k in 0..self.sig.len() {
            if self.ambito_de[k] != a || self.prof[k] != p {
                continue;
            }
            let t = self.t(k);
            if t.clase == ClaseToken::IdentificadorCitado {
                continue;
            }
            if let Some(c) = CLAUSULAS.iter().find(|c| t.valor.eq_ignore_ascii_case(c)) {
                if (*c == "GROUP" || *c == "ORDER") && !self.es(k + 1, "BY") {
                    continue;
                }
                // FOR UPDATE / FOR SHARE.
                if *c == "UPDATE" && k > 0 && self.t(k - 1).es("FOR") {
                    continue;
                }
                v.push((c.to_string(), k));
            }
        }
        v
    }

    /// Byte donde acaba (sin espacios) lo que va desde el token `k` hasta
    /// la siguiente cláusula de `siguientes` del mismo ámbito, o el final
    /// del ámbito.
    pub fn fin_de_clausula(&self, a: usize, k: usize, siguientes: &[&str]) -> usize {
        let cl = self.clausulas(a);
        let fin_k = cl
            .iter()
            .filter(|(c, j)| *j > k && siguientes.contains(&c.as_str()))
            .map(|(_, j)| *j)
            .next();
        let ultimo = match fin_k {
            Some(j) => j.saturating_sub(1),
            None => {
                // Último token del ámbito.
                let p = self.ambitos[a].prof;
                (k..self.sig.len())
                    .take_while(|&j| self.prof[j] >= p && !(self.prof[j] == p && self.t(j).es_signo(")")))
                    .last()
                    .unwrap_or(k)
            }
        };
        let mut u = ultimo;
        while u > k && self.t(u).es_signo(";") {
            u -= 1;
        }
        self.t(u).rango.end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nombres(a: &Analisis) -> Vec<(String, Option<String>, usize)> {
        a.tablas.iter().map(|t| (t.partes.join("."), t.alias.clone(), t.ambito)).collect()
    }

    #[test]
    fn tablas_y_alias() {
        let a = Analisis::new(
            Dialecto::Postgres,
            "SELECT * FROM public.clientes c, pedidos AS p LEFT JOIN lineas_pedido lp ON lp.pedido_id = p.id \
             WHERE c.id IN (SELECT cliente_id FROM facturas f) ORDER BY 1",
        );
        assert_eq!(
            nombres(&a),
            vec![
                ("public.clientes".into(), Some("c".into()), 0),
                ("pedidos".into(), Some("p".into()), 0),
                ("lineas_pedido".into(), Some("lp".into()), 0),
                ("facturas".into(), Some("f".into()), 1),
            ]
        );
        assert_eq!(a.ambitos.len(), 2);
    }

    #[test]
    fn tablas_de_dml() {
        let a = Analisis::new(Dialecto::Sqlite, "INSERT INTO t (a, b) SELECT x, y FROM u WHERE 1");
        assert_eq!(nombres(&a), vec![("t".into(), None, 0), ("u".into(), None, 0)]);
        let a = Analisis::new(Dialecto::MySql, "UPDATE clientes c JOIN pedidos p ON p.cliente_id = c.id SET c.x = 1");
        assert_eq!(nombres(&a).len(), 2);
        let a = Analisis::new(Dialecto::SqlServer, "UPDATE p SET p.x = 1 FROM pedidos p WITH (NOLOCK) JOIN c ON 1 = 1");
        assert_eq!(nombres(&a), vec![("pedidos".into(), Some("p".into()), 0), ("c".into(), None, 0)]);
        let a = Analisis::new(Dialecto::Postgres, "DELETE FROM a USING b WHERE a.id = b.id");
        assert_eq!(nombres(&a).len(), 2);
        let a = Analisis::new(Dialecto::Postgres, "SELECT * FROM t FOR UPDATE");
        assert_eq!(nombres(&a), vec![("t".into(), None, 0)]);
    }

    #[test]
    fn ctes_y_derivadas() {
        let a = Analisis::new(
            Dialecto::Postgres,
            "WITH ultimos AS (SELECT * FROM pedidos), b (x) AS (SELECT 1) \
             SELECT * FROM ultimos u JOIN (SELECT 1) d ON true, generate_series(1, 3) g",
        );
        assert_eq!(a.ctes, vec!["ultimos", "b"]);
        let n = nombres(&a);
        assert!(n.iter().any(|x| x.0 == "pedidos"));
        assert!(n.iter().any(|x| x.0 == "ultimos" && x.1.as_deref() == Some("u")));
        assert!(!n.iter().any(|x| x.0 == "generate_series"));
    }

    #[test]
    fn clausulas_y_fin() {
        let s = "SELECT a FROM t WHERE x = 1 AND (y = 2) ORDER BY a LIMIT 3";
        let a = Analisis::new(Dialecto::Sqlite, s);
        let c: Vec<String> = a.clausulas(0).into_iter().map(|x| x.0).collect();
        assert_eq!(c, vec!["SELECT", "FROM", "WHERE", "ORDER", "LIMIT"]);
        let k_where = a.clausulas(0)[2].1;
        let fin = a.fin_de_clausula(0, k_where, &["GROUP", "ORDER", "LIMIT"]);
        assert_eq!(&s[..fin], "SELECT a FROM t WHERE x = 1 AND (y = 2)");
    }
}
