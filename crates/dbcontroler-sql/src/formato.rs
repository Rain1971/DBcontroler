//! Formateador de SQL.
//!
//! La base es `sqlformat`, que trabaja sobre tokens (no necesita que la
//! consulta sea válida). Encima se aplican las preferencias que no cubre:
//! comas al principio de línea y compactar consultas cortas.

use serde::{Deserialize, Serialize};

use crate::Dialecto;
use crate::lexico::{ClaseToken, tokenizar_tolerante};

/// Mayúsculas de las palabras clave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CasoPalabras {
    #[default]
    Mayusculas,
    Minusculas,
    /// Como estaban.
    Conservar,
}

/// Preferencias del formateador (se guardan en las preferencias de la
/// interfaz).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpcionesFormato {
    /// Espacios por nivel; 0 = tabuladores.
    pub sangria: u8,
    pub palabras_clave: CasoPalabras,
    /// Líneas en blanco entre sentencias.
    pub lineas_entre_sentencias: u8,
    /// Los JOIN al mismo nivel que FROM.
    pub joins_arriba: bool,
    /// Listas que caben en este ancho se dejan en una línea.
    pub ancho_en_linea: usize,
    /// Comas al principio de línea (`, columna`).
    pub comas_delante: bool,
}

impl Default for OpcionesFormato {
    fn default() -> Self {
        OpcionesFormato {
            sangria: 2,
            palabras_clave: CasoPalabras::Mayusculas,
            lineas_entre_sentencias: 1,
            joins_arriba: true,
            ancho_en_linea: 60,
            comas_delante: false,
        }
    }
}

/// Formatea un script completo.
pub fn formatear(dialecto: Dialecto, sql: &str, opciones: &OpcionesFormato) -> String {
    let o = sqlformat::FormatOptions {
        indent: if opciones.sangria == 0 {
            sqlformat::Indent::Tabs
        } else {
            sqlformat::Indent::Spaces(opciones.sangria)
        },
        uppercase: match opciones.palabras_clave {
            CasoPalabras::Mayusculas => Some(true),
            CasoPalabras::Minusculas => Some(false),
            CasoPalabras::Conservar => None,
        },
        lines_between_queries: opciones.lineas_entre_sentencias.saturating_add(1),
        joins_as_top_level: opciones.joins_arriba,
        max_inline_block: opciones.ancho_en_linea,
        dialect: match dialecto {
            Dialecto::Postgres => sqlformat::Dialect::PostgreSql,
            Dialecto::SqlServer => sqlformat::Dialect::SQLServer,
            _ => sqlformat::Dialect::Generic,
        },
        ..Default::default()
    };
    let r = sqlformat::format(sql, &sqlformat::QueryParams::None, &o);
    if opciones.comas_delante { comas_al_principio(dialecto, &r) } else { r }
}

/// Deja una consulta en una sola línea (para el historial y los títulos).
///
/// Quita los comentarios, junta los espacios en uno solo y no deja espacios
/// tras `(` ni antes de `)`, `,`, `;` o `.`. Los textos y los
/// identificadores citados se respetan tal cual.
pub fn en_una_linea(dialecto: Dialecto, sql: &str) -> String {
    let mut r = String::with_capacity(sql.len());
    let mut espacio = false;
    for t in tokenizar_tolerante(dialecto, sql) {
        if t.es_relleno() {
            espacio = !r.is_empty();
            continue;
        }
        let pegado_detras = r.ends_with('(') || r.ends_with('.');
        let pegado_delante = matches!(t.texto.as_str(), ")" | "," | ";" | ".");
        if espacio && !pegado_detras && !pegado_delante {
            r.push(' ');
        }
        espacio = false;
        r.push_str(&t.texto);
    }
    r
}

/// Mueve las comas de final de línea al principio de la línea siguiente,
/// alineadas con la sangría de esa línea (`, columna`).
fn comas_al_principio(dialecto: Dialecto, sql: &str) -> String {
    let tokens = tokenizar_tolerante(dialecto, sql);
    let mut r = String::with_capacity(sql.len() + 16);
    let mut i = 0;
    while i < tokens.len() {
        let t = &tokens[i];
        if t.texto == "," && t.clase == ClaseToken::Puntuacion {
            // Espacios seguidos tras la coma (el tokenizador separa el salto
            // de línea de la sangría).
            let mut j = i + 1;
            let mut hueco = String::new();
            while let Some(x) = tokens.get(j).filter(|x| x.clase == ClaseToken::Espacio) {
                hueco.push_str(&x.texto);
                j += 1;
            }
            if hueco.contains('\n') {
                let largo = r.trim_end_matches([' ', '\t']).len();
                r.truncate(largo);
                r.push_str(&hueco);
                r.push_str(", ");
                i = j;
                continue;
            }
        }
        r.push_str(&t.texto);
        i += 1;
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatea_y_pone_mayusculas() {
        let r = formatear(Dialecto::Postgres, "select id, nombre from clientes where pais='ES'", &OpcionesFormato::default());
        assert!(r.starts_with("SELECT"), "{r}");
        assert!(r.contains("\nFROM"), "{r}");
        assert!(r.contains("WHERE"), "{r}");
    }

    #[test]
    fn una_linea() {
        let s = "SELECT a, -- comentario\n  b\nFROM t /* x */ WHERE f( 1 ) = 'a  b' ;";
        assert_eq!(en_una_linea(Dialecto::Postgres, s), "SELECT a, b FROM t WHERE f(1) = 'a  b';");
        assert_eq!(en_una_linea(Dialecto::Postgres, "SELECT p.id\n FROM t p"), "SELECT p.id FROM t p");
    }

    #[test]
    fn comas_delante() {
        let o = OpcionesFormato { comas_delante: true, ancho_en_linea: 0, ..Default::default() };
        let r = formatear(Dialecto::Postgres, "select a, b, 'x,\n y' from t", &o);
        assert!(!r.contains("a,") && !r.contains("b,"), "{r}");
        assert!(r.contains("\n  , b"), "{r}");
        assert!(r.contains("'x,\n y'"), "{r}");
    }

    /// Tokens significativos, sin distinguir mayúsculas en las palabras.
    fn significativos(d: Dialecto, s: &str) -> Vec<String> {
        tokenizar_tolerante(d, s)
            .into_iter()
            .filter(|t| !t.es_relleno())
            .map(|t| match t.clase {
                ClaseToken::PalabraClave | ClaseToken::Identificador => t.texto.to_lowercase(),
                _ => t.texto,
            })
            .collect()
    }

    #[test]
    fn propiedad_formatear_conserva_los_tokens() {
        use crate::lexico::pruebas::Azar;
        let piezas = [
            "select a, b from t where x = 1",
            "SELECT \"Año\", count(*) AS n FROM ventas v JOIN clientes c ON c.id = v.cliente_id GROUP BY 1",
            "update t set a = 'x''y' where id in (1, 2, 3)",
            "insert into t (a, b) values (1, 'ñ')",
            "delete from t where fecha < '2026-01-01' and not activo",
            "select case when a > 0 then 'pos' else 'neg' end from t order by a desc limit 5",
            "with c as (select 1 as n) select n from c union all select 2",
            "select a -- comentario\nfrom t",
        ];
        let mut azar = Azar::new(3);
        for d in Dialecto::TODOS {
            for _ in 0..60 {
                let sql = format!("{};\n{}", azar.elegir(&piezas), azar.elegir(&piezas));
                for comas in [false, true] {
                    let o = OpcionesFormato { comas_delante: comas, ..Default::default() };
                    let r = formatear(d, &sql, &o);
                    assert_eq!(significativos(d, &r), significativos(d, &sql), "{d}: {sql}\n=>\n{r}");
                }
            }
        }
    }
}
