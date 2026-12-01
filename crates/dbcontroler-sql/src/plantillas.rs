//! Plantillas (fragmentos) con marcadores al estilo de los editores:
//! `${1:tabla}` es el primer campo con «tabla» como texto inicial, `$0` es
//! dónde queda el cursor al final. Hay plantillas de serie por dialecto y
//! las del usuario se guardan en `~/.config/dbcontroler/plantillas.toml`.

use serde::{Deserialize, Serialize};

use crate::{Dialecto, Rango};

/// Plantilla.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plantilla {
    /// Lo que se escribe para invocarla (`sel`, `ins`, `cte`…).
    pub atajo: String,
    pub nombre: String,
    pub descripcion: String,
    /// Cuerpo con marcadores.
    pub cuerpo: String,
    /// Dialectos en los que aplica; vacío = todos.
    #[serde(default)]
    pub dialectos: Vec<Dialecto>,
    /// Es del usuario (se puede editar y borrar).
    #[serde(default)]
    pub propia: bool,
}

/// Campo de una plantilla expandida.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Campo {
    /// Número del marcador (0 = posición final del cursor).
    pub numero: u32,
    /// Rangos en el texto expandido (un mismo número puede repetirse y se
    /// edita a la vez).
    pub rangos: Vec<Rango>,
}

/// Plantilla expandida, lista para insertar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expandida {
    pub texto: String,
    /// Campos en orden de tabulación (el 0 al final).
    pub campos: Vec<Campo>,
}

/// Plantillas de serie para el dialecto.
///
/// En los cuerpos, `$$` es un `$` literal (los parámetros `$1` de
/// PostgreSQL se escriben `$$1`).
pub fn de_serie(dialecto: Dialecto) -> Vec<Plantilla> {
    use Dialecto::*;
    let d = dialecto;
    let mut v: Vec<Plantilla> = Vec::new();
    let mut p = |atajo: &str, nombre: &str, descripcion: &str, cuerpo: String, solo: bool| {
        v.push(Plantilla {
            atajo: atajo.into(),
            nombre: nombre.into(),
            descripcion: descripcion.into(),
            cuerpo,
            dialectos: if solo { vec![d] } else { Vec::new() },
            propia: false,
        })
    };
    let limite = |n: &str, cuerpo_select: &str| -> String {
        match d {
            SqlServer => cuerpo_select.replacen("SELECT ", &format!("SELECT TOP ({n}) "), 1),
            _ => format!("{cuerpo_select}\nLIMIT {n}"),
        }
    };
    p("sel", "Consulta", "SELECT con columnas y tabla.", limite("${3:100}", "SELECT ${2:*}\nFROM ${1:tabla}$0"), false);
    p(
        "selw",
        "Consulta con filtro",
        "SELECT con WHERE.",
        "SELECT ${2:*}\nFROM ${1:tabla}\nWHERE ${3:condición}$0".into(),
        false,
    );
    p("cnt", "Contar filas", "Cuenta las filas de una tabla.", "SELECT COUNT(*)\nFROM ${1:tabla}$0".into(), false);
    p(
        "gb",
        "Agrupar y contar",
        "Cuenta las filas de cada grupo, de más a menos.",
        "SELECT ${2:columna}, COUNT(*) AS cantidad\nFROM ${1:tabla}\nGROUP BY ${2:columna}\nORDER BY cantidad DESC$0".into(),
        false,
    );
    p(
        "dup",
        "Buscar duplicados",
        "Valores que aparecen más de una vez.",
        "SELECT ${2:columna}, COUNT(*) AS veces\nFROM ${1:tabla}\nGROUP BY ${2:columna}\nHAVING COUNT(*) > 1$0".into(),
        false,
    );
    p(
        "join",
        "Unión interna",
        "SELECT de dos tablas unidas.",
        "SELECT ${5:*}\nFROM ${1:tabla} ${2:a}\nJOIN ${3:otra} ${4:b} ON ${4:b}.${6:a_id} = ${2:a}.${7:id}$0".into(),
        false,
    );
    p(
        "ljoin",
        "Unión externa izquierda",
        "Todas las filas de la primera tabla, tengan pareja o no.",
        "SELECT ${5:*}\nFROM ${1:tabla} ${2:a}\nLEFT JOIN ${3:otra} ${4:b} ON ${4:b}.${6:a_id} = ${2:a}.${7:id}$0".into(),
        false,
    );
    p(
        "ins",
        "Insertar",
        "INSERT con lista de columnas.",
        "INSERT INTO ${1:tabla} (${2:columnas})\nVALUES (${3:valores});$0".into(),
        false,
    );
    p(
        "insel",
        "Insertar desde consulta",
        "INSERT … SELECT.",
        "INSERT INTO ${1:tabla} (${2:columnas})\nSELECT ${2:columnas}\nFROM ${3:origen}\nWHERE ${4:condición};$0".into(),
        false,
    );
    p(
        "upd",
        "Actualizar",
        "UPDATE con WHERE (nunca sin él).",
        "UPDATE ${1:tabla}\nSET ${2:columna} = ${3:valor}\nWHERE ${4:id} = ${5:valor};$0".into(),
        false,
    );
    p(
        "del",
        "Borrar",
        "DELETE con WHERE (nunca sin él).",
        "DELETE FROM ${1:tabla}\nWHERE ${2:id} = ${3:valor};$0".into(),
        false,
    );
    p(
        "cte",
        "Consulta con CTE",
        "WITH … AS (…) SELECT.",
        "WITH ${1:datos} AS (\n  SELECT ${3:*}\n  FROM ${2:tabla}\n)\nSELECT *\nFROM ${1:datos}$0".into(),
        false,
    );
    p(
        "case",
        "CASE",
        "Expresión condicional.",
        "CASE\n  WHEN ${1:condición} THEN ${2:valor}\n  ELSE ${3:otro}\nEND$0".into(),
        false,
    );
    p(
        "win",
        "Número de fila por grupo",
        "ROW_NUMBER() sobre una ventana.",
        "ROW_NUMBER() OVER (PARTITION BY ${1:grupo} ORDER BY ${2:orden} DESC) AS ${3:n}$0".into(),
        false,
    );
    p(
        "ex",
        "Existe",
        "Filas con alguna fila relacionada.",
        "SELECT *\nFROM ${1:tabla} ${2:a}\nWHERE EXISTS (\n  SELECT 1\n  FROM ${3:otra} ${4:b}\n  WHERE ${4:b}.${5:a_id} = ${2:a}.${6:id}\n)$0"
            .into(),
        false,
    );
    let (entero_auto, texto, fecha) = match d {
        MySql | MariaDb => ("int AUTO_INCREMENT", "varchar(${3:100})", "datetime(6) DEFAULT CURRENT_TIMESTAMP(6)"),
        Postgres => ("integer GENERATED BY DEFAULT AS IDENTITY", "varchar(${3:100})", "timestamp DEFAULT now()"),
        Sqlite => ("INTEGER", "text", "text DEFAULT CURRENT_TIMESTAMP"),
        SqlServer => ("int IDENTITY(1,1)", "nvarchar(${3:100})", "datetime2 DEFAULT SYSDATETIME()"),
    };
    p(
        "ct",
        "Crear tabla",
        "CREATE TABLE con clave primaria.",
        format!(
            "CREATE TABLE ${{1:tabla}} (\n  id {entero_auto} PRIMARY KEY,\n  ${{2:nombre}} {texto} NOT NULL,\n  creado {fecha}$0\n);"
        ),
        true,
    );
    p(
        "ci",
        "Crear índice",
        "CREATE INDEX sobre una o varias columnas.",
        "CREATE INDEX ${1:idx_tabla_columna} ON ${2:tabla} (${3:columna});$0".into(),
        false,
    );
    let columna_nueva = match d {
        SqlServer => "ALTER TABLE ${1:tabla} ADD ${2:columna} ${3:nvarchar(100)} NULL;$0",
        _ => "ALTER TABLE ${1:tabla} ADD COLUMN ${2:columna} ${3:varchar(100)};$0",
    };
    p("ac", "Añadir columna", "ALTER TABLE … ADD COLUMN.", columna_nueva.into(), true);
    let transaccion = match d {
        MySql | MariaDb => "START TRANSACTION;\n$0\nCOMMIT;",
        SqlServer => "BEGIN TRANSACTION;\n$0\nCOMMIT TRANSACTION;",
        _ => "BEGIN;\n$0\nCOMMIT;",
    };
    p("tx", "Transacción", "Bloque BEGIN … COMMIT.", transaccion.into(), true);
    let pagina = match d {
        SqlServer => "SELECT ${2:*}\nFROM ${1:tabla}\nORDER BY ${3:id}\nOFFSET ${4:0} ROWS FETCH NEXT ${5:50} ROWS ONLY$0",
        _ => "SELECT ${2:*}\nFROM ${1:tabla}\nORDER BY ${3:id}\nLIMIT ${5:50} OFFSET ${4:0}$0",
    };
    p("pag", "Paginar", "Una página de resultados en orden.", pagina.into(), true);
    let upsert = match d {
        MySql | MariaDb => {
            "INSERT INTO ${1:tabla} (${2:id}, ${3:columna})\nVALUES (${4:1}, ${5:valor})\nON DUPLICATE KEY UPDATE ${3:columna} = VALUES(${3:columna});$0"
        }
        Postgres | Sqlite => {
            "INSERT INTO ${1:tabla} (${2:id}, ${3:columna})\nVALUES (${4:1}, ${5:valor})\nON CONFLICT (${2:id}) DO UPDATE SET ${3:columna} = excluded.${3:columna};$0"
        }
        SqlServer => {
            "MERGE ${1:tabla} AS destino\nUSING (VALUES (${4:1}, ${5:valor})) AS origen (${2:id}, ${3:columna})\n  ON destino.${2:id} = origen.${2:id}\nWHEN MATCHED THEN UPDATE SET ${3:columna} = origen.${3:columna}\nWHEN NOT MATCHED THEN INSERT (${2:id}, ${3:columna}) VALUES (origen.${2:id}, origen.${3:columna});$0"
        }
    };
    p("ups", "Insertar o actualizar", "Inserta la fila o la actualiza si la clave ya existe.", upsert.into(), true);
    match d {
        Postgres => {
            p(
                "fn",
                "Función PL/pgSQL",
                "CREATE FUNCTION con cuerpo entre $$.",
                "CREATE OR REPLACE FUNCTION ${1:nombre}(${2:p integer})\nRETURNS ${3:integer}\nLANGUAGE plpgsql AS $$$$\nBEGIN\n  $0\n  RETURN ${4:p};\nEND;\n$$$$;"
                    .into(),
                true,
            );
            p("expl", "Plan real", "EXPLAIN ANALYZE con búferes.", "EXPLAIN (ANALYZE, BUFFERS)\n$0".into(), true);
        }
        Sqlite => {
            p("ti", "Columnas de una tabla", "PRAGMA table_info.", "PRAGMA table_info(${1:tabla});$0".into(), true);
            p("expl", "Plan", "EXPLAIN QUERY PLAN.", "EXPLAIN QUERY PLAN\n$0".into(), true);
        }
        MySql | MariaDb => {
            p("desc", "Describir tabla", "Columnas de una tabla.", "DESCRIBE ${1:tabla};$0".into(), true);
            p("expl", "Plan", "EXPLAIN de una consulta.", "EXPLAIN\n$0".into(), true);
        }
        SqlServer => {
            p(
                "proc",
                "Procedimiento",
                "CREATE OR ALTER PROCEDURE con su GO.",
                "CREATE OR ALTER PROCEDURE ${1:dbo}.${2:nombre}\n  @${3:id} int\nAS\nBEGIN\n  SET NOCOUNT ON;\n  $0\nEND\nGO".into(),
                true,
            );
            p("top", "Primeras filas", "SELECT TOP.", "SELECT TOP (${2:100}) *\nFROM ${1:tabla}$0".into(), true);
        }
    }
    v
}

/// Lee las plantillas del usuario de `plantillas.toml`:
///
/// ```toml
/// [[plantilla]]
/// atajo = "act"
/// nombre = "Clientes activos"
/// descripcion = "…"
/// cuerpo = "SELECT * FROM clientes WHERE activo$0"
/// dialectos = ["postgres"]
/// ```
///
/// Todas se marcan como propias.
pub fn leer_toml(texto: &str) -> crate::Result<Vec<Plantilla>> {
    #[derive(Deserialize)]
    struct Archivo {
        #[serde(default)]
        plantilla: Vec<Plantilla>,
    }
    let a: Archivo = toml::from_str(texto).map_err(|e| crate::Error::Invalido(format!("plantillas.toml no es válido: {e}")))?;
    Ok(a.plantilla.into_iter().map(|p| Plantilla { propia: true, ..p }).collect())
}

/// Escribe plantillas en el formato de [`leer_toml`].
pub fn escribir_toml(plantillas: &[Plantilla]) -> String {
    #[derive(Serialize)]
    struct Archivo<'a> {
        plantilla: &'a [Plantilla],
    }
    toml::to_string(&Archivo { plantilla: plantillas }).unwrap_or_default()
}

/// Plantillas de serie más las del usuario que aplican al dialecto; una
/// propia con el mismo atajo sustituye a la de serie.
pub fn combinar(dialecto: Dialecto, propias: &[Plantilla]) -> Vec<Plantilla> {
    let mut v: Vec<Plantilla> = de_serie(dialecto)
        .into_iter()
        .filter(|s| !propias.iter().any(|p| p.atajo == s.atajo && aplica(p, dialecto)))
        .collect();
    v.extend(propias.iter().filter(|p| aplica(p, dialecto)).cloned());
    v
}

fn aplica(p: &Plantilla, d: Dialecto) -> bool {
    p.dialectos.is_empty() || p.dialectos.contains(&d)
}

/// Expande una plantilla: quita los marcadores y devuelve dónde quedan los
/// campos. `$$` es un `$` literal.
///
/// Un número repetido se edita a la vez: si en un sitio lleva texto
/// (`${1:tabla}`) y en otro no (`$1`), los dos empiezan con ese texto. Los
/// marcadores se pueden anidar (`${1:a ${2:b}}`). Si no hay `$0`, el
/// cursor acaba al final.
pub fn expandir(cuerpo: &str) -> Expandida {
    // Primera pasada: el texto inicial de cada número.
    let mut iniciales: Vec<(u32, String)> = Vec::new();
    {
        let mut tmp = Expansor { texto: String::new(), campos: Vec::new(), iniciales: &[] };
        tmp.expandir(cuerpo, &mut iniciales);
    }
    let mut e = Expansor { texto: String::with_capacity(cuerpo.len()), campos: Vec::new(), iniciales: &iniciales };
    let mut nada = Vec::new();
    e.expandir(cuerpo, &mut nada);
    let mut campos = e.campos;
    if !campos.iter().any(|c| c.numero == 0) {
        let fin = e.texto.len();
        campos.push(Campo { numero: 0, rangos: vec![fin..fin] });
    }
    campos.sort_by_key(|c| if c.numero == 0 { u32::MAX } else { c.numero });
    Expandida { texto: e.texto, campos }
}

struct Expansor<'a> {
    texto: String,
    campos: Vec<Campo>,
    iniciales: &'a [(u32, String)],
}

impl Expansor<'_> {
    fn campo(&mut self, numero: u32, rango: Rango) {
        match self.campos.iter_mut().find(|c| c.numero == numero) {
            Some(c) => c.rangos.push(rango),
            None => self.campos.push(Campo { numero, rangos: vec![rango] }),
        }
    }

    /// Expande `s` añadiendo al texto; apunta en `iniciales` el primer
    /// texto de cada número.
    fn expandir(&mut self, s: &str, iniciales: &mut Vec<(u32, String)>) {
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\' && i + 1 < b.len() && (b[i + 1] == b'$' || b[i + 1] == b'}' || b[i + 1] == b'\\') {
                self.texto.push(b[i + 1] as char);
                i += 2;
                continue;
            }
            if b[i] != b'$' {
                let ch = s[i..].chars().next().unwrap_or(' ');
                self.texto.push(ch);
                i += ch.len_utf8();
                continue;
            }
            // `$$` → `$`
            if b.get(i + 1) == Some(&b'$') {
                self.texto.push('$');
                i += 2;
                continue;
            }
            // `$n`
            let digitos = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
            if digitos > 0 {
                let n: u32 = s[i + 1..i + 1 + digitos].parse().unwrap_or(0);
                let ini = self.texto.len();
                if let Some((_, t)) = self.iniciales.iter().find(|(m, _)| *m == n) {
                    self.texto.push_str(t);
                }
                let fin = self.texto.len();
                self.campo(n, ini..fin);
                i += 1 + digitos;
                continue;
            }
            // `${n:texto}` o `${n}`
            if b.get(i + 1) == Some(&b'{') {
                let digitos = b[i + 2..].iter().take_while(|c| c.is_ascii_digit()).count();
                if digitos > 0 {
                    let n: u32 = s[i + 2..i + 2 + digitos].parse().unwrap_or(0);
                    let mut j = i + 2 + digitos;
                    if b.get(j) == Some(&b'}') {
                        let ini = self.texto.len();
                        if let Some((_, t)) = self.iniciales.iter().find(|(m, _)| *m == n) {
                            self.texto.push_str(t);
                        }
                        let fin = self.texto.len();
                        self.campo(n, ini..fin);
                        i = j + 1;
                        continue;
                    }
                    if b.get(j) == Some(&b':') {
                        j += 1;
                        // Busca la llave que cierra, contando las anidadas.
                        let mut nivel = 1;
                        let mut k = j;
                        while k < b.len() {
                            match b[k] {
                                b'\\' => k += 1,
                                b'{' if k > 0 && b[k - 1] == b'$' => nivel += 1,
                                b'}' => {
                                    nivel -= 1;
                                    if nivel == 0 {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                            k += 1;
                        }
                        let interior = &s[j..k.min(s.len())];
                        let ini = self.texto.len();
                        self.expandir(interior, iniciales);
                        let fin = self.texto.len();
                        if !iniciales.iter().any(|(m, _)| *m == n) {
                            iniciales.push((n, self.texto[ini..fin].to_string()));
                        }
                        self.campo(n, ini..fin);
                        i = (k + 1).min(b.len());
                        continue;
                    }
                }
            }
            self.texto.push('$');
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expande_marcadores() {
        let e = expandir("SELECT ${2:*} FROM ${1:tabla} WHERE $1.id = $$1$0");
        assert_eq!(e.texto, "SELECT * FROM tabla WHERE tabla.id = $1");
        assert_eq!(e.campos.iter().map(|c| c.numero).collect::<Vec<_>>(), vec![1, 2, 0]);
        let uno = &e.campos[0];
        assert_eq!(uno.rangos.len(), 2);
        assert_eq!(&e.texto[uno.rangos[0].clone()], "tabla");
        assert_eq!(&e.texto[uno.rangos[1].clone()], "tabla");
        assert_eq!(e.campos[2].rangos, vec![e.texto.len()..e.texto.len()]);
    }

    #[test]
    fn anidados_y_sin_cero() {
        let e = expandir("a ${1:b ${2:c}} d ñ");
        assert_eq!(e.texto, "a b c d ñ");
        assert_eq!(&e.texto[e.campos[0].rangos[0].clone()], "b c");
        assert_eq!(&e.texto[e.campos[1].rangos[0].clone()], "c");
        assert_eq!(e.campos.last().unwrap().numero, 0);
        assert_eq!(e.campos.last().unwrap().rangos[0].start, e.texto.len());
        // Escapes y dólares sueltos.
        assert_eq!(expandir("\\${1:x} $ $a").texto, "${1:x} $ $a");
    }

    #[test]
    fn de_serie_por_dialecto() {
        for d in Dialecto::TODOS {
            let v = de_serie(d);
            assert!(v.iter().any(|p| p.atajo == "sel"));
            for p in &v {
                let e = expandir(&p.cuerpo);
                assert!(!e.texto.contains("${"), "{d} {}: {}", p.atajo, e.texto);
                for c in &e.campos {
                    for r in &c.rangos {
                        assert!(e.texto.is_char_boundary(r.start) && e.texto.is_char_boundary(r.end));
                    }
                }
            }
            let mut atajos: Vec<&str> = v.iter().map(|p| p.atajo.as_str()).collect();
            atajos.sort();
            let n = atajos.len();
            atajos.dedup();
            assert_eq!(n, atajos.len(), "atajos repetidos en {d}");
        }
        let sel = de_serie(Dialecto::SqlServer).into_iter().find(|p| p.atajo == "sel").unwrap();
        assert!(expandir(&sel.cuerpo).texto.starts_with("SELECT TOP (100) *"));
        let sel = de_serie(Dialecto::Postgres).into_iter().find(|p| p.atajo == "sel").unwrap();
        assert!(expandir(&sel.cuerpo).texto.ends_with("LIMIT 100"));
        let f = de_serie(Dialecto::Postgres).into_iter().find(|p| p.atajo == "fn").unwrap();
        assert!(expandir(&f.cuerpo).texto.contains("AS $$\nBEGIN"));
    }

    #[test]
    fn toml_de_usuario() {
        let t = "[[plantilla]]\natajo = \"sel\"\nnombre = \"Mía\"\ndescripcion = \"\"\ncuerpo = \"SELECT 1$0\"\n\
                 dialectos = [\"postgres\"]\n\n[[plantilla]]\natajo = \"x\"\nnombre = \"X\"\ndescripcion = \"d\"\ncuerpo = \"x\"\n";
        let v = leer_toml(t).unwrap();
        assert_eq!(v.len(), 2);
        assert!(v.iter().all(|p| p.propia));
        assert_eq!(leer_toml(&escribir_toml(&v)).unwrap(), v);
        let pg = combinar(Dialecto::Postgres, &v);
        assert_eq!(pg.iter().filter(|p| p.atajo == "sel").count(), 1);
        assert!(pg.iter().find(|p| p.atajo == "sel").unwrap().propia);
        let my = combinar(Dialecto::MySql, &v);
        assert!(!my.iter().find(|p| p.atajo == "sel").unwrap().propia);
        assert!(my.iter().any(|p| p.atajo == "x"));
        assert!(leer_toml("no es toml [").is_err());
    }
}
