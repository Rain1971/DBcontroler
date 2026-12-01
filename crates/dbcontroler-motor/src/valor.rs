//! Valores, columnas y motores unificados.
//!
//! Cada controlador convierte sus tipos a [`Valor`] sin perder información:
//! lo que no tiene equivalente exacto (decimales de PostgreSQL con 1000
//! dígitos, intervalos, geometrías…) va como texto con el tipo original.

use std::fmt;

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use dbcontroler_sql::{Dialecto, RefTabla};
use serde::{Deserialize, Serialize};

/// Motor de base de datos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Motor {
    MySql,
    MariaDb,
    Postgres,
    Sqlite,
    SqlServer,
}

impl Motor {
    pub const TODOS: [Motor; 5] = [Motor::MySql, Motor::MariaDb, Motor::Postgres, Motor::Sqlite, Motor::SqlServer];

    pub fn dialecto(self) -> Dialecto {
        match self {
            Motor::MySql => Dialecto::MySql,
            Motor::MariaDb => Dialecto::MariaDb,
            Motor::Postgres => Dialecto::Postgres,
            Motor::Sqlite => Dialecto::Sqlite,
            Motor::SqlServer => Dialecto::SqlServer,
        }
    }

    pub fn nombre(self) -> &'static str {
        self.dialecto().nombre()
    }

    /// Puerto TCP por defecto (`None` en SQLite).
    pub fn puerto_por_defecto(self) -> Option<u16> {
        match self {
            Motor::MySql | Motor::MariaDb => Some(3306),
            Motor::Postgres => Some(5432),
            Motor::Sqlite => None,
            Motor::SqlServer => Some(1433),
        }
    }

    /// Nombre del icono simbólico propio (en el recurso de la interfaz).
    pub fn icono(self) -> &'static str {
        match self {
            Motor::MySql => "dbc-mysql-symbolic",
            Motor::MariaDb => "dbc-mariadb-symbolic",
            Motor::Postgres => "dbc-postgres-symbolic",
            Motor::Sqlite => "dbc-sqlite-symbolic",
            Motor::SqlServer => "dbc-sqlserver-symbolic",
        }
    }
}

impl fmt::Display for Motor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.nombre())
    }
}

/// Tipo lógico de una columna: decide cómo se muestra, se alinea, se
/// edita y se ordena en la cuadrícula.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TipoLogico {
    Booleano,
    Entero,
    Decimal,
    Real,
    Texto,
    Binario,
    Fecha,
    Hora,
    FechaHora,
    FechaHoraZona,
    Intervalo,
    Uuid,
    Json,
    Xml,
    Lista,
    Geometria,
    Otro,
}

/// Valor de una celda.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Valor {
    Nulo,
    Booleano(bool),
    Entero(i64),
    EnteroSinSigno(u64),
    Real(f64),
    /// Decimal exacto en texto canónico (`-1234.5600`): sin límite de
    /// dígitos y sin pasar por coma flotante.
    Decimal(String),
    Texto(String),
    Binario(Vec<u8>),
    Fecha(NaiveDate),
    Hora(NaiveTime),
    FechaHora(NaiveDateTime),
    FechaHoraZona(DateTime<FixedOffset>),
    Uuid(uuid::Uuid),
    /// En caja: así el valor ocupa poco en la cuadrícula.
    Json(Box<serde_json::Value>),
    Lista(Vec<Valor>),
    /// Valor recortado al leerlo (textos o binarios mayores que
    /// `Peticion::max_bytes_celda`). La cuadrícula enseña el principio y
    /// carga el valor entero bajo demanda (por clave primaria).
    Recortado(Box<Recorte>),
    /// Tipo sin equivalente (intervalos, geometrías, rangos…), en el texto
    /// que da el servidor.
    Otro(Box<ValorOtro>),
}

/// Principio de un valor recortado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorte {
    pub inicio: String,
    /// Tamaño total en bytes.
    pub bytes: u64,
    pub binario: bool,
}

/// Valor de un tipo sin equivalente.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValorOtro {
    pub tipo: String,
    pub texto: String,
}

impl Valor {
    /// Valor JSON.
    pub fn json(v: serde_json::Value) -> Valor {
        Valor::Json(Box::new(v))
    }

    pub fn es_nulo(&self) -> bool {
        matches!(self, Valor::Nulo)
    }

    /// Texto para mostrar en una celda (una línea, sin comillas). Los
    /// binarios se muestran en hexadecimal recortado.
    pub fn mostrar(&self) -> String {
        match self {
            Valor::Nulo => "NULL".into(),
            Valor::Booleano(b) => if *b { "true" } else { "false" }.into(),
            Valor::Entero(n) => n.to_string(),
            Valor::EnteroSinSigno(n) => n.to_string(),
            Valor::Real(x) => x.to_string(),
            Valor::Decimal(s) | Valor::Texto(s) => s.clone(),
            Valor::Binario(b) => {
                let mut s = String::from("0x");
                for x in b.iter().take(32) {
                    s.push_str(&format!("{x:02X}"));
                }
                if b.len() > 32 {
                    s.push('…');
                }
                s
            }
            Valor::Fecha(d) => d.to_string(),
            Valor::Hora(t) => t.to_string(),
            Valor::FechaHora(t) => t.to_string(),
            Valor::FechaHoraZona(t) => t.to_rfc3339(),
            Valor::Uuid(u) => u.to_string(),
            Valor::Json(j) => j.to_string(),
            Valor::Lista(l) => texto_lista(l),
            Valor::Recortado(r) => format!("{}…", r.inicio),
            Valor::Otro(o) => o.texto.clone(),
        }
    }

    /// Texto completo para editarlo en una celda: como [`Valor::mostrar`]
    /// pero sin recortar los binarios (`0x` y todos los bytes), de forma que
    /// [`Valor::desde_texto`] devuelva el mismo valor.
    pub fn texto_editable(&self) -> String {
        match self {
            Valor::Binario(b) => format!("0x{}", hex(b)),
            otro => otro.mostrar(),
        }
    }

    /// Tipo lógico del valor (para valores sin columna, como parámetros).
    pub fn tipo(&self) -> TipoLogico {
        match self {
            Valor::Nulo | Valor::Otro(_) => TipoLogico::Otro,
            Valor::Booleano(_) => TipoLogico::Booleano,
            Valor::Entero(_) | Valor::EnteroSinSigno(_) => TipoLogico::Entero,
            Valor::Real(_) => TipoLogico::Real,
            Valor::Decimal(_) => TipoLogico::Decimal,
            Valor::Texto(_) => TipoLogico::Texto,
            Valor::Binario(_) => TipoLogico::Binario,
            Valor::Recortado(r) => if r.binario { TipoLogico::Binario } else { TipoLogico::Texto },
            Valor::Fecha(_) => TipoLogico::Fecha,
            Valor::Hora(_) => TipoLogico::Hora,
            Valor::FechaHora(_) => TipoLogico::FechaHora,
            Valor::FechaHoraZona(_) => TipoLogico::FechaHoraZona,
            Valor::Uuid(_) => TipoLogico::Uuid,
            Valor::Json(_) => TipoLogico::Json,
            Valor::Lista(_) => TipoLogico::Lista,
        }
    }

    /// Interpreta el texto escrito por el usuario en una celda según el
    /// tipo de la columna (`""` con columna nulable no es NULL: NULL se
    /// pone con su botón o Ctrl+0).
    pub fn desde_texto(texto: &str, tipo: TipoLogico) -> Result<Valor, String> {
        Self::desde_texto_en_zona(texto, tipo, None)
    }

    /// Como [`Valor::desde_texto`], pero una fecha y hora con zona escrita
    /// sin zona se interpreta en `zona` (la de los datos que se estaban
    /// viendo) en lugar de en la del equipo.
    pub fn desde_texto_en_zona(texto: &str, tipo: TipoLogico, zona: Option<FixedOffset>) -> Result<Valor, String> {
        let t = texto.trim();
        match tipo {
            TipoLogico::Texto | TipoLogico::Xml | TipoLogico::Otro | TipoLogico::Intervalo | TipoLogico::Geometria => {
                Ok(Valor::Texto(texto.to_string()))
            }
            TipoLogico::Booleano => match t.to_lowercase().as_str() {
                "1" | "true" | "t" | "verdadero" | "sí" | "si" | "s" | "yes" | "y" | "on" => Ok(Valor::Booleano(true)),
                "0" | "false" | "f" | "falso" | "no" | "n" | "off" => Ok(Valor::Booleano(false)),
                _ => Err(format!("«{t}» no es un valor lógico: escriba «true» o «false»")),
            },
            TipoLogico::Entero => {
                if let Ok(n) = t.parse::<i64>() {
                    Ok(Valor::Entero(n))
                } else if let Ok(n) = t.trim_start_matches('+').parse::<u64>() {
                    Ok(Valor::EnteroSinSigno(n))
                } else {
                    Err(format!("«{t}» no es un número entero"))
                }
            }
            TipoLogico::Decimal => normalizar_decimal(t)
                .map(Valor::Decimal)
                .ok_or_else(|| format!("«{t}» no es un número decimal (use el punto o la coma para los decimales)")),
            TipoLogico::Real => {
                let n = normalizar_decimal(t).unwrap_or_else(|| t.to_string());
                match n.to_ascii_lowercase().as_str() {
                    "nan" => Ok(Valor::Real(f64::NAN)),
                    "infinity" | "inf" => Ok(Valor::Real(f64::INFINITY)),
                    "-infinity" | "-inf" => Ok(Valor::Real(f64::NEG_INFINITY)),
                    _ => n.parse::<f64>().map(Valor::Real).map_err(|_| format!("«{t}» no es un número")),
                }
            }
            TipoLogico::Binario => {
                let hex = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).or_else(|| t.strip_prefix("\\x"));
                match hex {
                    Some(h) => desde_hex(h).map(Valor::Binario).ok_or_else(|| format!("«{t}» no es hexadecimal válido")),
                    None => Ok(Valor::Binario(texto.as_bytes().to_vec())),
                }
            }
            TipoLogico::Fecha => leer_fecha(t).map(Valor::Fecha).ok_or_else(|| format!("«{t}» no es una fecha (AAAA-MM-DD)")),
            TipoLogico::Hora => leer_hora(t).map(Valor::Hora).ok_or_else(|| format!("«{t}» no es una hora (HH:MM:SS)")),
            TipoLogico::FechaHora => leer_fecha_hora(t)
                .map(Valor::FechaHora)
                .ok_or_else(|| format!("«{t}» no es una fecha y hora (AAAA-MM-DD HH:MM:SS)")),
            TipoLogico::FechaHoraZona => leer_fecha_hora_zona_en(t, zona)
                .map(Valor::FechaHoraZona)
                .ok_or_else(|| format!("«{t}» no es una fecha y hora con zona (AAAA-MM-DD HH:MM:SS+01:00)")),
            TipoLogico::Uuid => uuid::Uuid::parse_str(t).map(Valor::Uuid).map_err(|_| format!("«{t}» no es un UUID válido")),
            TipoLogico::Json => serde_json::from_str(t).map(Valor::json).map_err(|e| format!("JSON no válido: {e}")),
            TipoLogico::Lista => {
                if t.starts_with('[') {
                    let v: serde_json::Value = serde_json::from_str(t).map_err(|e| format!("lista no válida: {e}"))?;
                    match v {
                        serde_json::Value::Array(a) => Ok(Valor::Lista(a.into_iter().map(desde_json).collect())),
                        _ => Err("se esperaba una lista".into()),
                    }
                } else if t.starts_with('{') {
                    leer_lista_postgres(t, TipoLogico::Texto).ok_or_else(|| format!("«{t}» no es una lista válida"))
                } else {
                    Err("una lista se escribe como {a,b,c} o [\"a\",\"b\"]".into())
                }
            }
        }
    }

    /// Comparación total para ordenar en memoria (NULL al final, números
    /// entre sí, textos con orden natural sin distinguir mayúsculas).
    pub fn comparar(&self, otro: &Valor) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, otro) {
            (Valor::Nulo, Valor::Nulo) => Ordering::Equal,
            (Valor::Nulo, _) => Ordering::Greater,
            (_, Valor::Nulo) => Ordering::Less,
            (Valor::Booleano(a), Valor::Booleano(b)) => a.cmp(b),
            (Valor::Entero(a), Valor::Entero(b)) => a.cmp(b),
            (Valor::EnteroSinSigno(a), Valor::EnteroSinSigno(b)) => a.cmp(b),
            (Valor::Fecha(a), Valor::Fecha(b)) => a.cmp(b),
            (Valor::Hora(a), Valor::Hora(b)) => a.cmp(b),
            (Valor::FechaHora(a), Valor::FechaHora(b)) => a.cmp(b),
            (Valor::FechaHoraZona(a), Valor::FechaHoraZona(b)) => a.cmp(b),
            (Valor::FechaHora(a), Valor::Fecha(b)) => a.cmp(&b.and_time(NaiveTime::MIN)),
            (Valor::Fecha(a), Valor::FechaHora(b)) => a.and_time(NaiveTime::MIN).cmp(b),
            (Valor::Uuid(a), Valor::Uuid(b)) => a.cmp(b),
            (Valor::Binario(a), Valor::Binario(b)) => a.cmp(b),
            (Valor::Lista(a), Valor::Lista(b)) => {
                for (x, y) in a.iter().zip(b) {
                    let o = x.comparar(y);
                    if o != Ordering::Equal {
                        return o;
                    }
                }
                a.len().cmp(&b.len())
            }
            (a, b) if a.es_numero() && b.es_numero() => comparar_numeros(a, b),
            (a, b) => {
                let (ra, rb) = (a.rango_orden(), b.rango_orden());
                if ra != rb && !(a.es_textual() && b.es_textual()) {
                    return ra.cmp(&rb);
                }
                comparar_natural(&a.mostrar(), &b.mostrar())
            }
        }
    }

    fn es_numero(&self) -> bool {
        matches!(self, Valor::Entero(_) | Valor::EnteroSinSigno(_) | Valor::Real(_) | Valor::Decimal(_))
    }

    fn es_textual(&self) -> bool {
        matches!(self, Valor::Texto(_) | Valor::Recortado(_) | Valor::Otro(_) | Valor::Json(_))
    }

    /// Orden entre tipos distintos: booleanos, números, fechas, textos,
    /// binarios y el resto.
    fn rango_orden(&self) -> u8 {
        match self {
            Valor::Booleano(_) => 0,
            Valor::Entero(_) | Valor::EnteroSinSigno(_) | Valor::Real(_) | Valor::Decimal(_) => 1,
            Valor::Fecha(_) | Valor::FechaHora(_) | Valor::FechaHoraZona(_) | Valor::Hora(_) => 2,
            Valor::Texto(_) | Valor::Recortado(_) | Valor::Otro(_) | Valor::Json(_) | Valor::Uuid(_) => 3,
            Valor::Binario(_) => 4,
            Valor::Lista(_) => 5,
            Valor::Nulo => 6,
        }
    }
}

/// Compara dos números de cualquier representación. Los decimales se
/// comparan de forma exacta entre sí; con el resto, como `f64`.
fn comparar_numeros(a: &Valor, b: &Valor) -> std::cmp::Ordering {
    if let (Valor::Decimal(x), Valor::Decimal(y)) = (a, b) {
        return comparar_decimales(x, y);
    }
    let f = |v: &Valor| match v {
        Valor::Entero(n) => *n as f64,
        Valor::EnteroSinSigno(n) => *n as f64,
        Valor::Real(x) => *x,
        Valor::Decimal(d) => d.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    };
    let (x, y) = (f(a), f(b));
    match x.partial_cmp(&y) {
        Some(o) => o,
        // NaN al final, como en PostgreSQL.
        None => x.is_nan().cmp(&y.is_nan()),
    }
}

/// Comparación exacta de dos decimales en texto canónico.
fn comparar_decimales(x: &str, y: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let partes = |s: &str| {
        let (neg, s) = match s.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, s.strip_prefix('+').unwrap_or(s)),
        };
        let (ent, frac) = s.split_once('.').unwrap_or((s, ""));
        let ent = ent.trim_start_matches('0').to_string();
        let frac = frac.trim_end_matches('0').to_string();
        let cero = ent.is_empty() && frac.is_empty();
        (neg && !cero, ent, frac)
    };
    let (na, ea, fa) = partes(x);
    let (nb, eb, fb) = partes(y);
    if x.contains(['e', 'E']) || y.contains(['e', 'E']) {
        return x.parse::<f64>().unwrap_or(0.0).partial_cmp(&y.parse::<f64>().unwrap_or(0.0)).unwrap_or(Ordering::Equal);
    }
    let abs = ea.len().cmp(&eb.len()).then_with(|| ea.cmp(&eb)).then_with(|| fa.cmp(&fb));
    match (na, nb) {
        (false, false) => abs,
        (true, true) => abs.reverse(),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
    }
}

/// Orden natural sin distinguir mayúsculas: «fila2» < «fila10».
pub fn comparar_natural(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let mut x = a.chars().peekable();
    let mut y = b.chars().peekable();
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(c) = x.peek().copied().filter(char::is_ascii_digit) {
                    na.push(c);
                    x.next();
                }
                let mut nb = String::new();
                while let Some(d) = y.peek().copied().filter(char::is_ascii_digit) {
                    nb.push(d);
                    y.next();
                }
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let o = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = plegar(c).cmp(&plegar(d));
                if o != Ordering::Equal {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

/// Letra en minúscula y sin tilde, para ordenar y buscar.
pub fn plegar(c: char) -> char {
    let c = c.to_lowercase().next().unwrap_or(c);
    match c {
        'á' | 'à' | 'ä' | 'â' | 'ã' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ç' => 'c',
        c => c,
    }
}

/// Normaliza un decimal escrito por el usuario (`1.234,5` no; `1234,5`
/// sí): devuelve el texto canónico con punto o `None` si no es un número.
pub fn normalizar_decimal(t: &str) -> Option<String> {
    let t = t.trim();
    let t = if !t.contains('.') && t.matches(',').count() == 1 { t.replace(',', ".") } else { t.to_string() };
    let cuerpo = t.strip_prefix(['-', '+']).unwrap_or(&t);
    let (mantisa, exponente) = match cuerpo.find(['e', 'E']) {
        Some(i) => (&cuerpo[..i], Some(&cuerpo[i + 1..])),
        None => (cuerpo, None),
    };
    let (ent, frac) = mantisa.split_once('.').unwrap_or((mantisa, ""));
    let ok = !(ent.is_empty() && frac.is_empty())
        && ent.chars().all(|c| c.is_ascii_digit())
        && frac.chars().all(|c| c.is_ascii_digit())
        && exponente.is_none_or(|e| {
            let e = e.strip_prefix(['-', '+']).unwrap_or(e);
            !e.is_empty() && e.chars().all(|c| c.is_ascii_digit())
        });
    ok.then(|| t.strip_prefix('+').unwrap_or(&t).to_string())
}

/// Hexadecimal en mayúsculas de unos bytes (sin prefijo).
pub fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02X}"));
    }
    s
}

/// Bytes desde hexadecimal (sin prefijo).
pub fn desde_hex(h: &str) -> Option<Vec<u8>> {
    let h: String = h.chars().filter(|c| !c.is_whitespace()).collect();
    if h.len() % 2 != 0 {
        return None;
    }
    (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).ok()).collect()
}

/// Fecha en los formatos habituales (ISO o día/mes/año).
pub fn leer_fecha(t: &str) -> Option<NaiveDate> {
    ["%Y-%m-%d", "%d/%m/%Y", "%d-%m-%Y", "%Y/%m/%d"].iter().find_map(|f| NaiveDate::parse_from_str(t, f).ok())
}

/// Hora `HH:MM[:SS[.fff]]`.
pub fn leer_hora(t: &str) -> Option<NaiveTime> {
    ["%H:%M:%S%.f", "%H:%M"].iter().find_map(|f| NaiveTime::parse_from_str(t, f).ok())
}

/// Fecha y hora sin zona (`T` o espacio; sin hora = medianoche).
pub fn leer_fecha_hora(t: &str) -> Option<NaiveDateTime> {
    ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M", "%d/%m/%Y %H:%M:%S", "%d/%m/%Y %H:%M"]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(t, f).ok())
        .or_else(|| leer_fecha(t).map(|d| d.and_time(NaiveTime::MIN)))
}

/// Fecha y hora con zona. Sin zona, se toma la del equipo.
pub fn leer_fecha_hora_zona(t: &str) -> Option<DateTime<FixedOffset>> {
    leer_fecha_hora_zona_en(t, None)
}

/// Fecha y hora con zona. Sin zona, se toma `zona` o, si no hay, la del
/// equipo.
pub fn leer_fecha_hora_zona_en(t: &str, zona: Option<FixedOffset>) -> Option<DateTime<FixedOffset>> {
    if let Ok(d) = DateTime::parse_from_rfc3339(t) {
        return Some(d);
    }
    for f in ["%Y-%m-%d %H:%M:%S%.f%#z", "%Y-%m-%dT%H:%M:%S%.f%#z", "%Y-%m-%d %H:%M:%S%.f %#z", "%Y-%m-%d %H:%M%#z"] {
        if let Ok(d) = DateTime::parse_from_str(t, f) {
            return Some(d);
        }
    }
    let local = leer_fecha_hora(t)?;
    use chrono::TimeZone;
    match zona {
        Some(z) => z.from_local_datetime(&local).earliest(),
        None => chrono::Local.from_local_datetime(&local).earliest().map(|d| d.fixed_offset()),
    }
}

/// Texto de una lista en el formato de matrices de PostgreSQL: los
/// elementos con comas, espacios, llaves, comillas, barras o el texto NULL
/// van entre comillas y escapados, de modo que [`leer_lista_postgres`]
/// devuelve los mismos elementos.
pub fn texto_lista(l: &[Valor]) -> String {
    let mut s = String::from("{");
    for (i, x) in l.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        match x {
            Valor::Nulo => s.push_str("NULL"),
            Valor::Lista(sub) => s.push_str(&texto_lista(sub)),
            otro => {
                let t = otro.texto_editable();
                let citar = t.is_empty()
                    || t.eq_ignore_ascii_case("null")
                    || t.chars().any(|c| matches!(c, ',' | '{' | '}' | '"' | '\\') || c.is_whitespace());
                if citar {
                    s.push('"');
                    for c in t.chars() {
                        if c == '"' || c == '\\' {
                            s.push('\\');
                        }
                        s.push(c);
                    }
                    s.push('"');
                } else {
                    s.push_str(&t);
                }
            }
        }
    }
    s.push('}');
    s
}

/// JSON a valor (para listas escritas como JSON).
pub fn desde_json(v: serde_json::Value) -> Valor {
    match v {
        serde_json::Value::Null => Valor::Nulo,
        serde_json::Value::Bool(b) => Valor::Booleano(b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Valor::Entero(i)
            } else if let Some(u) = n.as_u64() {
                Valor::EnteroSinSigno(u)
            } else {
                Valor::Real(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        serde_json::Value::String(s) => Valor::Texto(s),
        otro => Valor::json(otro),
    }
}

/// Lee una matriz en el formato de texto de PostgreSQL (`{1,2,NULL}`,
/// `{"a b","c\\"d"}`, `{{1,2},{3,4}}`). Los elementos se convierten con
/// [`Valor::desde_texto`] según `tipo`; si no se puede, quedan como texto.
pub fn leer_lista_postgres(t: &str, tipo: TipoLogico) -> Option<Valor> {
    // Quita un prefijo de dimensiones («[1:2]={…}»).
    let t = match t.find('=') {
        Some(i) if t.starts_with('[') => &t[i + 1..],
        _ => t,
    };
    let c: Vec<char> = t.chars().collect();
    let mut i = 0;
    let v = leer_lista_desde(&c, &mut i, tipo)?;
    (i == c.len()).then_some(v)
}

fn leer_lista_desde(c: &[char], i: &mut usize, tipo: TipoLogico) -> Option<Valor> {
    if c.get(*i) != Some(&'{') {
        return None;
    }
    *i += 1;
    let mut elementos = Vec::new();
    if c.get(*i) == Some(&'}') {
        *i += 1;
        return Some(Valor::Lista(elementos));
    }
    loop {
        match c.get(*i)? {
            '{' => elementos.push(leer_lista_desde(c, i, tipo)?),
            '"' => {
                *i += 1;
                let mut s = String::new();
                loop {
                    match c.get(*i)? {
                        '\\' => {
                            s.push(*c.get(*i + 1)?);
                            *i += 2;
                        }
                        '"' => {
                            *i += 1;
                            break;
                        }
                        x => {
                            s.push(*x);
                            *i += 1;
                        }
                    }
                }
                elementos.push(Valor::desde_texto(&s, tipo).unwrap_or(Valor::Texto(s)));
            }
            _ => {
                let mut s = String::new();
                while let Some(&x) = c.get(*i) {
                    if x == ',' || x == '}' {
                        break;
                    }
                    s.push(x);
                    *i += 1;
                }
                let s = s.trim().to_string();
                if s.eq_ignore_ascii_case("NULL") {
                    elementos.push(Valor::Nulo);
                } else {
                    elementos.push(Valor::desde_texto(&s, tipo).unwrap_or(Valor::Texto(s)));
                }
            }
        }
        match c.get(*i)? {
            ',' => *i += 1,
            '}' => {
                *i += 1;
                return Some(Valor::Lista(elementos));
            }
            _ => return None,
        }
    }
}

/// Fila de resultados. Caja de longitud fija: ocupa menos que un `Vec`.
pub type Fila = Box<[Valor]>;

/// De dónde sale una columna de un resultado (si el servidor lo dice o se
/// deduce de la consulta); hace falta para editar resultados.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrigenColumna {
    pub tabla: RefTabla,
    pub columna: String,
}

/// Columna de un conjunto de resultados.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Columna {
    pub nombre: String,
    /// Tipo que da el servidor (`varchar`, `int4`, `DATETIME2`…).
    pub tipo_servidor: String,
    pub tipo: TipoLogico,
    pub nulable: Option<bool>,
    pub longitud: Option<u32>,
    pub precision: Option<u8>,
    pub escala: Option<u8>,
    pub origen: Option<OrigenColumna>,
}

impl Columna {
    /// Columna con solo nombre y tipo.
    pub fn simple(nombre: &str, tipo_servidor: &str, tipo: TipoLogico) -> Self {
        Columna {
            nombre: nombre.into(),
            tipo_servidor: tipo_servidor.into(),
            tipo,
            nulable: None,
            longitud: None,
            precision: None,
            escala: None,
            origen: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tamano_contenido() {
        // La cuadrícula guarda millones: el valor no debe crecer sin querer.
        assert!(std::mem::size_of::<Valor>() <= 40, "{}", std::mem::size_of::<Valor>());
    }

    #[test]
    fn desde_texto_por_tipo() {
        use TipoLogico as T;
        assert_eq!(Valor::desde_texto("42", T::Entero), Ok(Valor::Entero(42)));
        assert_eq!(Valor::desde_texto("18446744073709551615", T::Entero), Ok(Valor::EnteroSinSigno(u64::MAX)));
        assert!(Valor::desde_texto("4x", T::Entero).unwrap_err().contains("no es un número entero"));
        assert_eq!(Valor::desde_texto("12,50", T::Decimal), Ok(Valor::Decimal("12.50".into())));
        assert_eq!(Valor::desde_texto("sí", T::Booleano), Ok(Valor::Booleano(true)));
        assert_eq!(Valor::desde_texto("0xCAFE", T::Binario), Ok(Valor::Binario(vec![0xCA, 0xFE])));
        assert_eq!(
            Valor::desde_texto("2026-11-30 10:20", T::FechaHora),
            Ok(Valor::FechaHora(NaiveDate::from_ymd_opt(2026, 11, 30).unwrap().and_hms_opt(10, 20, 0).unwrap()))
        );
        let z = Valor::desde_texto("2026-11-30 10:20:00+02:00", T::FechaHoraZona).unwrap();
        assert_eq!(z.mostrar(), "2026-11-30T10:20:00+02:00");
        assert!(Valor::desde_texto("{1,2", T::Lista).is_err());
        assert_eq!(
            Valor::desde_texto("{1,NULL,\"a,b\"}", T::Lista),
            Ok(Valor::Lista(vec![Valor::Texto("1".into()), Valor::Nulo, Valor::Texto("a,b".into())]))
        );
        assert_eq!(
            leer_lista_postgres("{{1,2},{3,4}}", T::Entero),
            Some(Valor::Lista(vec![
                Valor::Lista(vec![Valor::Entero(1), Valor::Entero(2)]),
                Valor::Lista(vec![Valor::Entero(3), Valor::Entero(4)])
            ]))
        );
        assert!(Valor::desde_texto("{\"a\":", T::Json).is_err());
    }

    #[test]
    fn comparaciones() {
        use std::cmp::Ordering::*;
        assert_eq!(Valor::Nulo.comparar(&Valor::Entero(1)), Greater);
        assert_eq!(Valor::Entero(2).comparar(&Valor::Real(2.5)), Less);
        assert_eq!(Valor::Decimal("10.5".into()).comparar(&Valor::Decimal("9.99".into())), Greater);
        assert_eq!(Valor::Decimal("-10".into()).comparar(&Valor::Decimal("-9".into())), Less);
        assert_eq!(Valor::Decimal("1.50".into()).comparar(&Valor::Decimal("1.5".into())), Equal);
        assert_eq!(Valor::Texto("fila2".into()).comparar(&Valor::Texto("Fila10".into())), Less);
        assert_eq!(Valor::Texto("b".into()).comparar(&Valor::Texto("A".into())), Greater);
        assert_eq!(Valor::Entero(5).comparar(&Valor::Texto("a".into())), Less);
    }

    #[test]
    fn mostrar_valores() {
        assert_eq!(Valor::Binario(vec![0xCA, 0xFE]).mostrar(), "0xCAFE");
        assert_eq!(Valor::Lista(vec![Valor::Entero(1), Valor::Nulo]).mostrar(), "{1,NULL}");
        assert_eq!(Motor::MariaDb.dialecto(), Dialecto::MariaDb);
        assert_eq!(Motor::Postgres.puerto_por_defecto(), Some(5432));
    }

    #[test]
    fn listas_ida_y_vuelta() {
        // Elementos con coma, espacios, llaves, comillas, barras, vacío y el
        // texto NULL: al mostrarlos y volver a leerlos no se reparten.
        let l = Valor::Lista(vec![
            Valor::Texto("a,b".into()),
            Valor::Texto("c".into()),
            Valor::Texto("con espacio".into()),
            Valor::Texto("{x}".into()),
            Valor::Texto("di \"hola\"".into()),
            Valor::Texto("C:\\ruta".into()),
            Valor::Texto(String::new()),
            Valor::Texto("NULL".into()),
            Valor::Nulo,
        ]);
        let t = l.mostrar();
        assert_eq!(t, r#"{"a,b",c,"con espacio","{x}","di \"hola\"","C:\\ruta","","NULL",NULL}"#);
        assert_eq!(Valor::desde_texto(&t, TipoLogico::Lista), Ok(l));
    }

    #[test]
    fn binario_editable_sin_perdida() {
        // El texto para editar un binario vuelve al mismo valor (antes, el
        // volcado hexadecimal legible se guardaba como bytes ASCII).
        let b = Valor::Binario((0..100u8).collect());
        assert_eq!(Valor::desde_texto(&b.texto_editable(), TipoLogico::Binario), Ok(b));
    }

    #[test]
    fn zona_de_los_datos() {
        let z = FixedOffset::east_opt(0).unwrap();
        let v = Valor::desde_texto_en_zona("2026-01-01 10:00:00", TipoLogico::FechaHoraZona, Some(z)).unwrap();
        assert_eq!(v.mostrar(), "2026-01-01T10:00:00+00:00");
    }
}
