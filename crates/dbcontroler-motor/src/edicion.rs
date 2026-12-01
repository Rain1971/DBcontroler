//! Edición de filas: INSERT, UPDATE y DELETE seguros por clave.
//!
//! * Solo se edita una tabla con clave de fila (primaria o única no nula,
//!   ver [`crate::introspeccion::DetalleTabla::clave_de_fila`]). Sin clave,
//!   la cuadrícula es de solo lectura y lo explica.
//! * Cada cambio genera una sentencia con parámetros (nunca se concatenan
//!   valores en el SQL que se ejecuta). La vista previa, con literales, es
//!   solo para enseñarla.
//! * Todas las sentencias de un lote se aplican en una transacción; si
//!   alguna no afecta exactamente a una fila, se deshace todo
//!   ([`crate::Error::FilaCambiada`]).
//! * Con `comprobar_originales`, el WHERE de UPDATE y DELETE incluye además
//!   los valores originales de las columnas cambiadas (bloqueo optimista):
//!   si otro usuario la cambió entretanto, no se pisa.

use std::collections::HashMap;

use dbcontroler_sql::{Dialecto, RefTabla};
use serde::{Deserialize, Serialize};

use crate::valor::Valor;
use crate::{Error, Result};

/// Pareja columna = valor.
pub type ColumnaValor = (String, Valor);

/// Un cambio de la cuadrícula.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CambioFila {
    /// Fila nueva: solo las columnas con valor (el resto toma su DEFAULT).
    Insertar { valores: Vec<ColumnaValor> },
    /// `clave`: valores de la clave de fila tal como se leyeron.
    /// `cambios`: columnas cambiadas con su valor nuevo.
    /// `originales`: valores originales de las columnas cambiadas.
    Actualizar { clave: Vec<ColumnaValor>, cambios: Vec<ColumnaValor>, originales: Vec<ColumnaValor> },
    Borrar { clave: Vec<ColumnaValor> },
}

/// Lote de cambios sobre una tabla.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoteCambios {
    pub tabla: RefTabla,
    /// Columnas de la clave de fila.
    pub clave: Vec<String>,
    pub cambios: Vec<CambioFila>,
    pub comprobar_originales: bool,
    /// Pedir con `RETURNING`/`OUTPUT` la fila guardada (valores por defecto
    /// y autoincrementos) para refrescarla en la cuadrícula.
    pub devolver_filas: bool,
}

/// Sentencia lista para ejecutar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SentenciaPreparada {
    /// SQL con marcadores del dialecto (`?`, `$n`, `@Pn`).
    pub sql: String,
    pub parametros: Vec<Valor>,
    /// Filas que debe afectar (`Some(1)` en UPDATE y DELETE; `None` si no
    /// se comprueba).
    pub esperadas: Option<u64>,
}

/// Resultado de aplicar un lote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultadoCambios {
    pub insertadas: u64,
    pub actualizadas: u64,
    pub borradas: u64,
    /// Filas devueltas por `RETURNING`/`OUTPUT` en el orden de los cambios
    /// (vacío si no se pidieron o el motor no lo admite).
    pub filas: Vec<Vec<ColumnaValor>>,
}

/// Tipos de las columnas de la tabla que se edita (nombre de columna →
/// tipo SQL sin modificadores). En PostgreSQL, con ellos cada valor se pasa
/// como texto y se convierte en el servidor (`$1::tipo`): así se comparan y
/// se guardan sin pérdida enumerados, intervalos, `inet`, `money`,
/// `numeric` de cualquier tamaño o `char(n)` con su relleno.
pub type TiposColumnas = HashMap<String, String>;

/// Genera las sentencias de un lote.
pub fn preparar(dialecto: Dialecto, lote: &LoteCambios) -> Result<Vec<SentenciaPreparada>> {
    preparar_con_tipos(dialecto, lote, None)
}

/// Tipos de PostgreSQL sin igualdad exacta (o sin operador `=`): no se
/// usan para comprobar los valores originales.
fn sin_igualdad_pg(tipo: &str) -> bool {
    let t = tipo.rsplit('.').next().unwrap_or(tipo).trim_matches('"').trim_start_matches('_');
    matches!(t, "json" | "xml" | "point" | "line" | "lseg" | "box" | "path" | "polygon" | "circle")
}

/// Como [`preparar`], con los tipos de las columnas si se conocen.
pub fn preparar_con_tipos(dialecto: Dialecto, lote: &LoteCambios, tipos: Option<&TiposColumnas>) -> Result<Vec<SentenciaPreparada>> {
    if lote.clave.is_empty() && lote.cambios.iter().any(|c| !matches!(c, CambioFila::Insertar { .. })) {
        return Err(Error::SinClave(lote.tabla.sql(dialecto)));
    }
    let tabla = lote.tabla.sql(dialecto);
    let c = |n: &str| dialecto.citar(n);
    let tipos = tipos.filter(|_| dialecto == Dialecto::Postgres);
    let mut r = Vec::with_capacity(lote.cambios.len());
    for cambio in &lote.cambios {
        let mut parametros = Vec::new();
        let marcador = |col: &str, v: &Valor, p: &mut Vec<Valor>| -> Result<String> {
            p.push(parametro(col, v, tipos)?);
            Ok(marca(dialecto, col, p.len(), tipos))
        };
        match cambio {
            CambioFila::Insertar { valores } => {
                let sql = if valores.is_empty() {
                    match dialecto {
                        Dialecto::MySql | Dialecto::MariaDb => format!("INSERT INTO {tabla} () VALUES ()"),
                        _ => format!("INSERT INTO {tabla} DEFAULT VALUES"),
                    }
                } else {
                    let cols: Vec<String> = valores.iter().map(|(n, _)| c(n)).collect();
                    let marcas: Vec<String> = valores.iter().map(|(n, v)| marcador(n, v, &mut parametros)).collect::<Result<_>>()?;
                    format!("INSERT INTO {tabla} ({}) VALUES ({})", cols.join(", "), marcas.join(", "))
                };
                r.push(SentenciaPreparada { sql, parametros, esperadas: Some(1) });
            }
            CambioFila::Actualizar { clave, cambios, originales } => {
                if cambios.is_empty() {
                    continue;
                }
                comprobar_clave(&lote.clave, clave, &tabla)?;
                let set: Vec<String> = cambios
                    .iter()
                    .map(|(n, v)| Ok(format!("{} = {}", c(n), marcador(n, v, &mut parametros)?)))
                    .collect::<Result<_>>()?;
                let mut donde = condiciones(dialecto, clave, &mut parametros, tipos, true)?;
                if lote.comprobar_originales {
                    donde.extend(condiciones(dialecto, originales, &mut parametros, tipos, false)?);
                }
                let sql = format!("UPDATE {tabla} SET {} WHERE {}", set.join(", "), donde.join(" AND "));
                r.push(SentenciaPreparada { sql, parametros, esperadas: Some(1) });
            }
            CambioFila::Borrar { clave } => {
                comprobar_clave(&lote.clave, clave, &tabla)?;
                let donde = condiciones(dialecto, clave, &mut parametros, tipos, true)?;
                let sql = format!("DELETE FROM {tabla} WHERE {}", donde.join(" AND "));
                r.push(SentenciaPreparada { sql, parametros, esperadas: Some(1) });
            }
        }
    }
    Ok(r)
}

/// Marcador del parámetro `n` de la columna `col` (con conversión al tipo
/// de la columna en PostgreSQL si se conoce).
fn marca(dialecto: Dialecto, col: &str, n: usize, tipos: Option<&TiposColumnas>) -> String {
    match tipos.and_then(|t| t.get(col)) {
        Some(tipo) => format!("{}::{tipo}", dialecto.parametro(n)),
        None => dialecto.parametro(n),
    }
}

/// Valor que se enlaza: con tipos de PostgreSQL, su texto (el servidor lo
/// convierte); un valor recortado no se puede escribir.
fn parametro(col: &str, v: &Valor, tipos: Option<&TiposColumnas>) -> Result<Valor> {
    if matches!(v, Valor::Recortado(_)) {
        return Err(Error::Interno(format!("el valor de «{col}» está recortado: cárguelo entero antes de guardarlo")));
    }
    Ok(match tipos.and_then(|t| t.get(col)) {
        Some(_) if !v.es_nulo() => Valor::Texto(texto_postgres(v)),
        _ => v.clone(),
    })
}

/// Texto de un valor en el formato de entrada de PostgreSQL.
pub(crate) fn texto_postgres(v: &Valor) -> String {
    match v {
        Valor::Real(x) if x.is_nan() => "NaN".into(),
        Valor::Real(x) if x.is_infinite() => if *x > 0.0 { "Infinity" } else { "-Infinity" }.into(),
        Valor::Binario(b) => format!("\\x{}", crate::valor::hex(b)),
        otro => otro.texto_editable(),
    }
}

/// ¿Se puede comparar exactamente este valor con `=`? Los reales de MySQL,
/// MariaDB y SQL Server (FLOAT de 4 bytes), los JSON (que el servidor
/// normaliza), los recortados y los tipos sin equivalente (geometrías,
/// `inet`…) no: no se usan para comprobar los originales.
fn comparable(dialecto: Dialecto, col: &str, v: &Valor, tipos: Option<&TiposColumnas>) -> bool {
    if let Some(t) = tipos.and_then(|t| t.get(col)) {
        return !sin_igualdad_pg(t) && !matches!(v, Valor::Recortado(_));
    }
    match v {
        Valor::Json(_) | Valor::Recortado(_) => false,
        Valor::Real(_) => matches!(dialecto, Dialecto::Postgres | Dialecto::Sqlite),
        Valor::Otro(_) => dialecto == Dialecto::Postgres && tipos.is_some(),
        _ => true,
    }
}

/// `col = $n` o `col IS NULL` para cada pareja. En la clave, todos (un
/// valor recortado es un error); en los originales, solo los comparables.
fn condiciones(
    dialecto: Dialecto,
    parejas: &[ColumnaValor],
    parametros: &mut Vec<Valor>,
    tipos: Option<&TiposColumnas>,
    clave: bool,
) -> Result<Vec<String>> {
    let mut r = Vec::new();
    for (n, v) in parejas {
        if !clave && !comparable(dialecto, n, v, tipos) {
            continue;
        }
        if v.es_nulo() {
            r.push(format!("{} IS NULL", dialecto.citar(n)));
        } else {
            parametros.push(parametro(n, v, tipos)?);
            r.push(format!("{} = {}", dialecto.citar(n), marca(dialecto, n, parametros.len(), tipos)));
        }
    }
    Ok(r)
}

/// La clave del cambio debe traer exactamente las columnas de la clave de
/// fila: así nunca sale un WHERE que abarque más de una fila.
fn comprobar_clave(columnas: &[String], clave: &[ColumnaValor], tabla: &str) -> Result<()> {
    let mut a: Vec<&str> = columnas.iter().map(String::as_str).collect();
    let mut b: Vec<&str> = clave.iter().map(|(n, _)| n.as_str()).collect();
    a.sort_unstable();
    b.sort_unstable();
    if a.is_empty() || a != b {
        return Err(Error::SinClave(tabla.to_string()));
    }
    Ok(())
}

/// Script legible con los valores como literales, para la ventana
/// «Revisar cambios». No se ejecuta nunca.
pub fn vista_previa(dialecto: Dialecto, lote: &LoteCambios) -> Result<String> {
    let mut s = String::new();
    for p in preparar(dialecto, lote)? {
        s.push_str(&sustituir_parametros(dialecto, &p.sql, &p.parametros));
        s.push_str(";\n");
    }
    Ok(s)
}

/// Sustituye los marcadores por literales (solo para enseñar).
fn sustituir_parametros(dialecto: Dialecto, sql: &str, parametros: &[Valor]) -> String {
    match dialecto {
        Dialecto::MySql | Dialecto::MariaDb | Dialecto::Sqlite => {
            // Los `?` dentro de identificadores citados no son marcadores.
            let (comilla, _) = dialecto.comillas();
            let mut citado = false;
            let mut it = parametros.iter();
            let mut r = String::with_capacity(sql.len());
            for ch in sql.chars() {
                if ch == comilla {
                    citado = !citado;
                }
                if ch == '?' && !citado {
                    r.push_str(&it.next().map(|v| literal(dialecto, v)).unwrap_or_else(|| "?".into()));
                } else {
                    r.push(ch);
                }
            }
            r
        }
        Dialecto::Postgres | Dialecto::SqlServer => {
            // Una sola pasada fuera de comillas: el texto de un valor ya
            // sustituido (que puede contener «$1») no se vuelve a tocar.
            let (prefijo, cierre) = if dialecto == Dialecto::Postgres { ('$', '"') } else { ('@', ']') };
            let apertura = if dialecto == Dialecto::Postgres { '"' } else { '[' };
            let c: Vec<char> = sql.chars().collect();
            let mut r = String::with_capacity(sql.len());
            let mut i = 0;
            let mut citado = false;
            while i < c.len() {
                let ch = c[i];
                if citado {
                    citado = ch != cierre;
                } else if ch == apertura {
                    citado = true;
                } else if ch == prefijo {
                    let inicio = if dialecto == Dialecto::SqlServer && c.get(i + 1) == Some(&'P') { i + 2 } else { i + 1 };
                    let mut fin = inicio;
                    while fin < c.len() && c[fin].is_ascii_digit() {
                        fin += 1;
                    }
                    let n: Option<usize> = c[inicio..fin].iter().collect::<String>().parse().ok();
                    if let Some(v) = n.and_then(|n| parametros.get(n.wrapping_sub(1))) {
                        r.push_str(&literal(dialecto, v));
                        i = fin;
                        continue;
                    }
                }
                r.push(ch);
                i += 1;
            }
            r
        }
    }
}

/// Literal SQL de un valor (para vistas previas, exportación a INSERT y
/// volcados).
pub fn literal(dialecto: Dialecto, v: &Valor) -> String {
    match v {
        Valor::Nulo => "NULL".into(),
        Valor::Booleano(b) => match dialecto {
            Dialecto::SqlServer | Dialecto::Sqlite => if *b { "1" } else { "0" }.into(),
            _ => if *b { "TRUE" } else { "FALSE" }.into(),
        },
        Valor::Entero(n) => n.to_string(),
        Valor::EnteroSinSigno(n) => n.to_string(),
        Valor::Real(x) if x.is_finite() => format!("{x:?}"),
        Valor::Real(x) => match dialecto {
            Dialecto::Postgres => format!("'{}'::float8", texto_postgres(v)),
            // SQLite guarda ±Inf al leer 9e999; NaN no existe (es NULL).
            Dialecto::Sqlite if x.is_infinite() => if *x > 0.0 { "9e999" } else { "-9e999" }.into(),
            _ => "NULL /* no representable */".into(),
        },
        Valor::Decimal(d) => d.clone(),
        Valor::Binario(b) => {
            let hex: String = b.iter().map(|x| format!("{x:02X}")).collect();
            match dialecto {
                Dialecto::Postgres => format!("'\\x{hex}'::bytea"),
                Dialecto::SqlServer => format!("0x{hex}"),
                _ => format!("X'{hex}'"),
            }
        }
        Valor::Json(j) => dialecto.literal_texto(&j.to_string()),
        // En PostgreSQL, el texto de la matriz sin tipo: el servidor lo
        // convierte al tipo de la columna (date[], uuid[]…; '{}' si está vacía).
        Valor::Lista(_) => dialecto.literal_texto(&v.mostrar()),
        // Lo recortado no se puede escribir: quien llama debe cargar antes
        // el valor completo.
        Valor::Recortado(_) => "NULL /* valor recortado */".into(),
        Valor::FechaHoraZona(t) => match dialecto {
            // MySQL y MariaDB no aceptan la zona en el literal: en UTC (los
            // volcados empiezan con SET time_zone = '+00:00').
            Dialecto::MySql | Dialecto::MariaDb => {
                dialecto.literal_texto(&t.naive_utc().format("%Y-%m-%d %H:%M:%S%.f").to_string())
            }
            _ => dialecto.literal_texto(&t.to_rfc3339()),
        },
        // Geometrías de MySQL y MariaDB: 4 bytes de SRID y el WKB.
        Valor::Otro(o) if matches!(dialecto, Dialecto::MySql | Dialecto::MariaDb) && geometria_mysql(o).is_some() => {
            geometria_mysql(o).unwrap_or_default()
        }
        otro => dialecto.literal_texto(&otro.mostrar()),
    }
}

/// `ST_GeomFromWKB(X'…', srid)` de una geometría leída de MySQL.
fn geometria_mysql(o: &crate::valor::ValorOtro) -> Option<String> {
    let tipo = o.tipo.to_ascii_uppercase();
    let es_geo = ["GEOMETRY", "POINT", "LINESTRING", "POLYGON", "MULTIPOINT", "MULTILINESTRING", "MULTIPOLYGON", "GEOMETRYCOLLECTION"]
        .contains(&tipo.as_str());
    let b = crate::valor::desde_hex(o.texto.strip_prefix("0x")?)?;
    if !es_geo || b.len() < 5 {
        return None;
    }
    let srid = u32::from_le_bytes(b[..4].try_into().ok()?);
    Some(format!("ST_GeomFromWKB(X'{}', {srid})", crate::valor::hex(&b[4..])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lote(cambios: Vec<CambioFila>) -> LoteCambios {
        LoteCambios {
            tabla: RefTabla::new(Some("public"), "clientes"),
            clave: vec!["id".into()],
            cambios,
            comprobar_originales: true,
            devolver_filas: false,
        }
    }

    #[test]
    fn update_por_clave_con_parametros() {
        let l = lote(vec![CambioFila::Actualizar {
            clave: vec![("id".into(), Valor::Entero(7))],
            cambios: vec![("nombre".into(), Valor::Texto("O'Brien".into()))],
            originales: vec![("nombre".into(), Valor::Nulo)],
        }]);
        let p = preparar(Dialecto::Postgres, &l).unwrap();
        assert_eq!(p[0].sql, "UPDATE public.clientes SET \"nombre\" = $1 WHERE \"id\" = $2 AND \"nombre\" IS NULL");
        assert_eq!(p[0].parametros.len(), 2);
        assert_eq!(p[0].esperadas, Some(1));
        let v = vista_previa(Dialecto::Postgres, &l).unwrap();
        assert!(v.contains("SET \"nombre\" = 'O''Brien' WHERE \"id\" = 7"), "{v}");
    }

    #[test]
    fn edicion_de_una_tabla_de_otra_base() {
        // SQL Server, base activa master, tabla CONTABILIDAD.dbo.Cola_Envios:
        // UPDATE, DELETE e INSERT llevan la base y nunca tocan una tabla del
        // mismo nombre de master.
        let mut l = lote(vec![
            CambioFila::Actualizar {
                clave: vec![("id".into(), Valor::Entero(7))],
                cambios: vec![("Estado".into(), Valor::Entero(2))],
                originales: vec![],
            },
            CambioFila::Borrar { clave: vec![("id".into(), Valor::Entero(8))] },
            CambioFila::Insertar { valores: vec![("Estado".into(), Valor::Entero(1))] },
        ]);
        l.tabla = RefTabla::en_base(Some("CONTABILIDAD"), Some("dbo"), "Cola_Envios");
        let p = preparar(Dialecto::SqlServer, &l).unwrap();
        assert_eq!(p[0].sql, "UPDATE CONTABILIDAD.dbo.Cola_Envios SET [Estado] = @P1 WHERE [id] = @P2");
        assert_eq!(p[1].sql, "DELETE FROM CONTABILIDAD.dbo.Cola_Envios WHERE [id] = @P1");
        assert_eq!(p[2].sql, "INSERT INTO CONTABILIDAD.dbo.Cola_Envios ([Estado]) VALUES (@P1)");
        // Nombres con punto y corchetes: cada parte citada por separado.
        l.tabla = RefTabla::en_base(Some("CONT.2018"), Some("dbo"), "a]b");
        assert_eq!(preparar(Dialecto::SqlServer, &l).unwrap()[1].sql, "DELETE FROM [CONT.2018].dbo.[a]]b] WHERE [id] = @P1");
        // En MySQL la base es el esquema; en PostgreSQL la base no se
        // escribe (la sesión pasa a ella antes de aplicar el lote).
        l.tabla = RefTabla::new(Some("otra"), "clientes");
        assert_eq!(preparar(Dialecto::MariaDb, &l).unwrap()[1].sql, "DELETE FROM otra.clientes WHERE `id` = ?");
        l.tabla = RefTabla::en_base(Some("otra"), Some("public"), "clientes");
        assert_eq!(preparar(Dialecto::Postgres, &l).unwrap()[1].sql, "DELETE FROM public.clientes WHERE \"id\" = $1");
        l.tabla = RefTabla::new(Some("aux"), "clientes");
        assert_eq!(preparar(Dialecto::Sqlite, &l).unwrap()[1].sql, "DELETE FROM aux.clientes WHERE \"id\" = ?");
    }

    #[test]
    fn sin_clave_no_se_edita() {
        let mut l = lote(vec![CambioFila::Borrar { clave: vec![("nombre".into(), Valor::Texto("x".into()))] }]);
        assert!(matches!(preparar(Dialecto::MySql, &l), Err(Error::SinClave(_))));
        l.clave.clear();
        assert!(matches!(preparar(Dialecto::MySql, &l), Err(Error::SinClave(_))));
    }

    #[test]
    fn insert_y_delete() {
        let l = lote(vec![
            CambioFila::Insertar { valores: vec![("nombre".into(), Valor::Texto("Ana".into()))] },
            CambioFila::Insertar { valores: vec![] },
            CambioFila::Borrar { clave: vec![("id".into(), Valor::Entero(3))] },
        ]);
        let p = preparar(Dialecto::SqlServer, &l).unwrap();
        // «public» es reservada en SQL Server: se cita.
        assert_eq!(p[0].sql, "INSERT INTO [public].clientes ([nombre]) VALUES (@P1)");
        assert_eq!(p[1].sql, "INSERT INTO [public].clientes DEFAULT VALUES");
        assert_eq!(p[2].sql, "DELETE FROM [public].clientes WHERE [id] = @P1");
        let m = preparar(Dialecto::MySql, &l).unwrap();
        assert_eq!(m[1].sql, "INSERT INTO public.clientes () VALUES ()");
        assert_eq!(literal(Dialecto::Sqlite, &Valor::Binario(vec![1, 255])), "X'01FF'");
    }

    #[test]
    fn vista_previa_de_una_pasada() {
        // El texto de $2 contiene «$1»: no se vuelve a sustituir.
        let l = lote(vec![CambioFila::Actualizar {
            clave: vec![("id".into(), Valor::Entero(5))],
            cambios: vec![("nota".into(), Valor::Texto("precio $1".into()))],
            originales: vec![],
        }]);
        let v = vista_previa(Dialecto::Postgres, &l).unwrap();
        assert!(v.contains("SET \"nota\" = 'precio $1' WHERE \"id\" = 5"), "{v}");
        let v = vista_previa(Dialecto::SqlServer, &LoteCambios { cambios: vec![CambioFila::Actualizar {
            clave: vec![("id".into(), Valor::Entero(5))],
            cambios: vec![("nota".into(), Valor::Texto("@P1".into()))],
            originales: vec![],
        }], ..l.clone() }).unwrap();
        assert!(v.contains("SET [nota] = '@P1' WHERE [id] = 5"), "{v}");
    }

    #[test]
    fn tipos_y_originales() {
        let mut tipos = TiposColumnas::new();
        tipos.insert("id".into(), "pg_catalog.bpchar".into());
        tipos.insert("total".into(), "pg_catalog.numeric".into());
        tipos.insert("datos".into(), "pg_catalog.json".into());
        let grande = "0.1234567890123456789012345678901234567890";
        let l = lote(vec![CambioFila::Actualizar {
            clave: vec![("id".into(), Valor::Texto("ES   ".into()))],
            cambios: vec![("total".into(), Valor::Decimal(grande.into()))],
            originales: vec![("total".into(), Valor::Decimal("1".into())), ("datos".into(), Valor::json(serde_json::json!({"a": 1})))],
        }]);
        let p = preparar_con_tipos(Dialecto::Postgres, &l, Some(&tipos)).unwrap();
        // Texto convertido en el servidor (sin pasar por rust_decimal) y el
        // json, sin operador «=», fuera de la comprobación.
        assert_eq!(
            p[0].sql,
            "UPDATE public.clientes SET \"total\" = $1::pg_catalog.numeric WHERE \"id\" = $2::pg_catalog.bpchar AND \"total\" = $3::pg_catalog.numeric"
        );
        assert_eq!(p[0].parametros[0], Valor::Texto(grande.into()));
        assert_eq!(p[0].parametros[1], Valor::Texto("ES   ".into()));
        // MySQL: los FLOAT leídos no se comparan con «=».
        let l = lote(vec![CambioFila::Actualizar {
            clave: vec![("id".into(), Valor::Entero(1))],
            cambios: vec![("peso".into(), Valor::Real(0.2))],
            originales: vec![("peso".into(), Valor::Real(0.1))],
        }]);
        assert_eq!(preparar(Dialecto::MariaDb, &l).unwrap()[0].sql, "UPDATE public.clientes SET `peso` = ? WHERE `id` = ?");
        // Un valor recortado no se escribe.
        let r = Valor::Recortado(Box::new(crate::valor::Recorte { inicio: "abc".into(), bytes: 9, binario: false }));
        let l = lote(vec![CambioFila::Borrar { clave: vec![("id".into(), r)] }]);
        assert!(preparar(Dialecto::Sqlite, &l).is_err());
    }

    #[test]
    fn literales_por_dialecto() {
        use chrono::TimeZone;
        let z = chrono::FixedOffset::east_opt(3600).unwrap().with_ymd_and_hms(2026, 1, 1, 11, 0, 0).unwrap();
        assert_eq!(literal(Dialecto::MariaDb, &Valor::FechaHoraZona(z)), "'2026-01-01 10:00:00'");
        assert_eq!(literal(Dialecto::Postgres, &Valor::FechaHoraZona(z)), "'2026-01-01T11:00:00+01:00'");
        let fechas = Valor::Lista(vec![Valor::Fecha(chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()), Valor::Nulo]);
        assert_eq!(literal(Dialecto::Postgres, &fechas), "'{2026-01-01,NULL}'");
        assert_eq!(literal(Dialecto::Postgres, &Valor::Lista(vec![])), "'{}'");
        assert_eq!(literal(Dialecto::Sqlite, &Valor::Real(f64::INFINITY)), "9e999");
        assert_eq!(literal(Dialecto::Postgres, &Valor::Real(f64::NEG_INFINITY)), "'-Infinity'::float8");
        let punto = crate::motores::comun::otro("POINT", "0x000000000101000000000000000000F03F0000000000000040".into());
        assert_eq!(literal(Dialecto::MariaDb, &punto), "ST_GeomFromWKB(X'0101000000000000000000F03F0000000000000040', 0)");
    }
}
