//! Tokenizador con posiciones (para resaltar, completar y subrayar) y
//! división de scripts en sentencias.
//!
//! Hay dos niveles:
//!
//! * [`tokenizar`] y [`tokenizar_tolerante`] usan el tokenizador de
//!   `sqlparser` para el dialecto y devuelven tokens que cubren el texto
//!   entero, con su rango en bytes y su posición (línea y columna).
//! * [`dividir_sentencias`] usa un escáner propio, más sencillo y rápido,
//!   que solo distingue código, textos, identificadores citados y
//!   comentarios. Así entiende las órdenes de cliente que no son SQL
//!   (`DELIMITER` de MySQL y MariaDB, `GO` de SQL Server) y los cuerpos de
//!   rutinas y disparadores con `;` dentro.

use serde::{Deserialize, Serialize};
use sqlparser::keywords::Keyword;
use sqlparser::tokenizer::{Token, Tokenizer, Whitespace};

use crate::{Dialecto, Error, Posicion, Rango, Result};

/// Clase de un token, pensada para el resaltado y el autocompletado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClaseToken {
    PalabraClave,
    Identificador,
    IdentificadorCitado,
    Texto,
    Numero,
    /// `?`, `$1`, `:nombre`, `@p`.
    Parametro,
    Operador,
    /// `,`, `;`, `(`, `)`, `.`.
    Puntuacion,
    Comentario,
    Espacio,
    /// Carácter que el tokenizador no reconoce.
    Desconocido,
}

/// Token con su texto y su posición en el original.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenSql {
    pub clase: ClaseToken,
    /// Texto exacto del original (con comillas si las tenía).
    pub texto: String,
    /// Valor sin comillas para identificadores y textos; igual que `texto`
    /// en el resto.
    pub valor: String,
    pub rango: Rango,
    pub posicion: Posicion,
}

impl TokenSql {
    /// ¿Es una palabra sin citar (clave o identificador) igual a `p`, sin
    /// distinguir mayúsculas?
    pub fn es(&self, p: &str) -> bool {
        matches!(self.clase, ClaseToken::PalabraClave | ClaseToken::Identificador) && self.valor.eq_ignore_ascii_case(p)
    }

    /// ¿Es un espacio o un comentario?
    pub fn es_relleno(&self) -> bool {
        matches!(self.clase, ClaseToken::Espacio | ClaseToken::Comentario)
    }

    /// ¿Es una palabra (clave, identificador o identificador citado)?
    pub fn es_palabra(&self) -> bool {
        matches!(self.clase, ClaseToken::PalabraClave | ClaseToken::Identificador | ClaseToken::IdentificadorCitado)
    }

    /// ¿Es el signo de puntuación u operador `s`?
    pub fn es_signo(&self, s: &str) -> bool {
        matches!(self.clase, ClaseToken::Puntuacion | ClaseToken::Operador) && self.texto == s
    }
}

/// Tokeniza `sql`. Si hay un error (comilla sin cerrar…), devuelve
/// [`Error::Sintaxis`] con la posición; el editor usa entonces
/// [`tokenizar_tolerante`].
pub fn tokenizar(dialecto: Dialecto, sql: &str) -> Result<Vec<TokenSql>> {
    let mapa = MapaPosiciones::new(sql);
    tokenizar_con(dialecto, sql, &mapa).map_err(|(mensaje, linea, columna)| {
        let inicio = match sin_cerrar(dialecto, sql) {
            Some(p) => p,
            None => mapa.byte(linea, columna),
        };
        Error::Sintaxis { mensaje, posicion: mapa.posicion(inicio), rango: Some(inicio..sql.len()) }
    })
}

fn tokenizar_con(
    dialecto: Dialecto,
    sql: &str,
    mapa: &MapaPosiciones,
) -> std::result::Result<Vec<TokenSql>, (String, u64, u64)> {
    let d = dialecto.analizador();
    let tokens = Tokenizer::new(d.as_ref(), sql)
        .tokenize_with_location()
        .map_err(|e| (traducir_mensaje_tokenizador(&e.message), e.location.line, e.location.column))?;
    let inicios: Vec<usize> = tokens.iter().map(|t| mapa.byte(t.span.start.line, t.span.start.column)).collect();
    let mut r = Vec::with_capacity(tokens.len());
    for (i, t) in tokens.iter().enumerate() {
        if t.token == Token::EOF {
            continue;
        }
        let inicio = inicios[i];
        let fin = inicios.get(i + 1).copied().unwrap_or(sql.len()).max(inicio);
        if fin == inicio {
            continue;
        }
        let texto = sql[inicio..fin].to_string();
        let (clase, valor) = clasificar(&t.token, &texto);
        r.push(TokenSql {
            clase,
            texto,
            valor,
            rango: inicio..fin,
            posicion: Posicion { linea: t.span.start.line as u32, columna: t.span.start.column as u32 },
        });
    }
    Ok(r)
}

/// Como [`tokenizar`], pero nunca falla: lo que no se puede tokenizar
/// (desde el error hasta el final) queda como un único token:
/// [`ClaseToken::Texto`] si empieza por comilla simple,
/// [`ClaseToken::IdentificadorCitado`] si empieza por la comilla de los
/// identificadores, [`ClaseToken::Comentario`] si es un comentario sin
/// cerrar y [`ClaseToken::Desconocido`] en el resto de casos.
pub fn tokenizar_tolerante(dialecto: Dialecto, sql: &str) -> Vec<TokenSql> {
    let mapa = MapaPosiciones::new(sql);
    let (_, linea, columna) = match tokenizar_con(dialecto, sql, &mapa) {
        Ok(t) => return t,
        Err(e) => e,
    };
    // El punto de corte: el principio del texto o comentario sin cerrar si
    // el escáner lo encuentra; si no, donde dice el tokenizador.
    let mut corte = match sin_cerrar(dialecto, sql) {
        Some(p) => p,
        None => mapa.byte(linea, columna).min(sql.len()),
    };
    let mut intentos = 0;
    let mut prefijo = loop {
        if corte == 0 {
            break Vec::new();
        }
        let parte = &sql[..corte];
        match tokenizar_con(dialecto, parte, &MapaPosiciones::new(parte)) {
            Ok(t) => break t,
            Err((_, l, c)) => {
                intentos += 1;
                let nuevo = mapa.byte(l, c).min(corte);
                corte = if intentos >= 16 {
                    0
                } else if nuevo < corte {
                    nuevo
                } else {
                    anterior_limite(sql, corte)
                };
            }
        }
    };
    let resto = &sql[corte..];
    let (a, _) = dialecto.comillas();
    let clase = if resto.starts_with('\'') || resto.starts_with("N'") || resto.starts_with("E'") {
        ClaseToken::Texto
    } else if resto.starts_with(a) || resto.starts_with('"') {
        ClaseToken::IdentificadorCitado
    } else if resto.starts_with("/*") {
        ClaseToken::Comentario
    } else {
        ClaseToken::Desconocido
    };
    let valor = match clase {
        ClaseToken::Texto => resto.trim_start_matches(['N', 'E']).chars().skip(1).collect(),
        ClaseToken::IdentificadorCitado => resto.chars().skip(1).collect(),
        _ => resto.to_string(),
    };
    let posicion = mapa.posicion(corte);
    prefijo.push(TokenSql { clase, texto: resto.to_string(), valor, rango: corte..sql.len(), posicion });
    prefijo
}

/// Sentencia de un script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sentencia {
    /// Texto sin el separador final ni espacios alrededor.
    pub texto: String,
    /// Rango en el script original (sin el separador).
    pub rango: Rango,
    pub posicion: Posicion,
}

/// Divide un script en sentencias. Respeta textos, comentarios, cuerpos
/// `$$…$$` de PostgreSQL, `BEGIN … END` de disparadores y rutinas (SQLite,
/// MySQL, MariaDB), la orden `DELIMITER` de los clientes de MySQL y MariaDB
/// y las líneas `GO` de SQL Server. Las sentencias vacías (o solo con
/// comentarios) se omiten.
///
/// Particularidades:
///
/// * `GO n` repite el lote: sus sentencias aparecen `n` veces seguidas
///   (con el mismo rango), que es como lo ejecutan los clientes de SQL
///   Server.
/// * En SQL Server, un lote que empieza por `CREATE`/`ALTER` de una rutina,
///   disparador o vista, o que declara variables (`DECLARE`), no se parte
///   por `;` desde ese punto: va entero hasta el siguiente `GO`, porque las
///   variables y los cuerpos de las rutinas viven en el lote. Lo mismo un
///   bloque `BEGIN … END` o `IF … BEGIN … END`.
pub fn dividir_sentencias(dialecto: Dialecto, script: &str) -> Vec<Sentencia> {
    Divisor::new(dialecto, script).dividir()
}

/// Sentencia que contiene la posición `cursor` (byte), o la anterior si el
/// cursor está entre dos. Es lo que ejecuta Ctrl+Intro.
pub fn sentencia_en(dialecto: Dialecto, script: &str, cursor: usize) -> Option<Sentencia> {
    dividir_sentencias(dialecto, script).into_iter().take_while(|s| s.rango.start <= cursor).last()
}

fn clasificar(t: &Token, texto: &str) -> (ClaseToken, String) {
    match t {
        Token::Word(w) if w.quote_style.is_some() => (ClaseToken::IdentificadorCitado, w.value.clone()),
        Token::Word(w) if w.keyword != Keyword::NoKeyword => (ClaseToken::PalabraClave, w.value.clone()),
        Token::Word(w) => (ClaseToken::Identificador, w.value.clone()),
        Token::Number(..) => (ClaseToken::Numero, texto.to_string()),
        Token::SingleQuotedString(s)
        | Token::DoubleQuotedString(s)
        | Token::TripleSingleQuotedString(s)
        | Token::TripleDoubleQuotedString(s)
        | Token::NationalStringLiteral(s)
        | Token::EscapedStringLiteral(s)
        | Token::UnicodeStringLiteral(s)
        | Token::SingleQuotedByteStringLiteral(s)
        | Token::DoubleQuotedByteStringLiteral(s)
        | Token::SingleQuotedRawStringLiteral(s)
        | Token::DoubleQuotedRawStringLiteral(s)
        | Token::HexStringLiteral(s) => (ClaseToken::Texto, s.clone()),
        Token::DollarQuotedString(s) => (ClaseToken::Texto, s.value.clone()),
        Token::Placeholder(_) => (ClaseToken::Parametro, texto.to_string()),
        Token::Whitespace(Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_)) => {
            (ClaseToken::Comentario, texto.to_string())
        }
        Token::Whitespace(_) => (ClaseToken::Espacio, texto.to_string()),
        Token::Comma | Token::SemiColon | Token::LParen | Token::RParen | Token::Period => {
            (ClaseToken::Puntuacion, texto.to_string())
        }
        Token::Char(_) => (ClaseToken::Desconocido, texto.to_string()),
        _ => (ClaseToken::Operador, texto.to_string()),
    }
}

/// Conversión entre bytes y (línea, columna) de un texto. Las columnas
/// cuentan caracteres y empiezan en 1, como las de `sqlparser`.
pub(crate) struct MapaPosiciones<'a> {
    texto: &'a str,
    lineas: Vec<usize>,
    /// La línea es ASCII (la columna coincide con el byte).
    ascii: Vec<bool>,
}

impl<'a> MapaPosiciones<'a> {
    pub(crate) fn new(texto: &'a str) -> Self {
        let mut lineas = vec![0];
        lineas.extend(texto.match_indices('\n').map(|(i, _)| i + 1));
        let ascii = lineas
            .iter()
            .enumerate()
            .map(|(i, &ini)| {
                let fin = lineas.get(i + 1).copied().unwrap_or(texto.len());
                texto.as_bytes()[ini..fin].is_ascii()
            })
            .collect();
        MapaPosiciones { texto, lineas, ascii }
    }

    /// Byte de la posición (línea, columna). Lo que cae fuera, al final.
    pub(crate) fn byte(&self, linea: u64, columna: u64) -> usize {
        if linea == 0 {
            return self.texto.len();
        }
        let l = linea as usize - 1;
        let Some(&inicio) = self.lineas.get(l) else {
            return self.texto.len();
        };
        let col = columna.saturating_sub(1) as usize;
        if self.ascii[l] {
            // Sin pasar del principio de la línea siguiente (siempre es un
            // límite de carácter).
            let fin_linea = self.lineas.get(l + 1).copied().unwrap_or(self.texto.len());
            return (inicio + col).min(fin_linea);
        }
        self.texto[inicio..].char_indices().nth(col).map(|(i, _)| inicio + i).unwrap_or(self.texto.len())
    }

    /// Posición (línea y columna desde 1) de un byte.
    pub(crate) fn posicion(&self, byte: usize) -> Posicion {
        let byte = byte.min(self.texto.len());
        let l = match self.lineas.binary_search(&byte) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let inicio = self.lineas[l];
        let columna = if self.ascii[l] { byte - inicio } else { self.texto[inicio..byte].chars().count() };
        Posicion { linea: l as u32 + 1, columna: columna as u32 + 1 }
    }

    /// Rango en bytes de un `Span` de `sqlparser` (fin exclusivo). `None` si
    /// el span está vacío.
    pub(crate) fn rango(&self, span: sqlparser::tokenizer::Span) -> Option<Rango> {
        if span.start.line == 0 {
            return None;
        }
        let a = self.byte(span.start.line, span.start.column);
        let b = self.byte(span.end.line, span.end.column).max(a);
        Some(a..b)
    }
}

fn anterior_limite(s: &str, mut i: usize) -> usize {
    if i == 0 {
        return 0;
    }
    i -= 1;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Traduce los mensajes del tokenizador de `sqlparser` (en inglés).
fn traducir_mensaje_tokenizador(m: &str) -> String {
    if m.contains("Unterminated string") {
        "falta cerrar un texto entre comillas".into()
    } else if m.contains("comment") {
        "falta cerrar un comentario /* … */".into()
    } else if m.contains("Expected close delimiter") || m.contains("delimited") {
        "falta cerrar un identificador entre comillas".into()
    } else if m.contains("dollar") {
        "falta cerrar un bloque $$ … $$".into()
    } else {
        format!("texto no reconocido ({m})")
    }
}

// ---------------------------------------------------------------------------
// Escáner propio: código, textos, identificadores citados y comentarios.
// ---------------------------------------------------------------------------

/// Qué es lo que empieza en una posición del texto.
pub(crate) enum Trozo {
    /// Texto, identificador citado o comentario que acaba en el byte dado
    /// (exclusivo). `cerrado` es falso si llega al final sin cerrar.
    Saltar { fin: usize, cerrado: bool, comentario: bool },
    /// Código normal (un carácter).
    Codigo,
}

/// Mira qué empieza en `i` (que debe ser un límite de carácter).
pub(crate) fn trozo_en(dialecto: Dialecto, s: &str, i: usize) -> Trozo {
    let b = s.as_bytes();
    let c = b[i];
    let sig = b.get(i + 1).copied();
    let mysql = matches!(dialecto, Dialecto::MySql | Dialecto::MariaDb);
    match c {
        b'-' if sig == Some(b'-') => {
            let fin = s[i..].find('\n').map_or(s.len(), |p| i + p);
            Trozo::Saltar { fin, cerrado: true, comentario: true }
        }
        b'#' if mysql => {
            let fin = s[i..].find('\n').map_or(s.len(), |p| i + p);
            Trozo::Saltar { fin, cerrado: true, comentario: true }
        }
        b'/' if sig == Some(b'*') => {
            let anidados = dialecto == Dialecto::Postgres;
            let mut nivel = 1;
            let mut j = i + 2;
            while j < b.len() {
                if b[j] == b'*' && b.get(j + 1) == Some(&b'/') {
                    nivel -= 1;
                    j += 2;
                    if nivel == 0 || !anidados {
                        return Trozo::Saltar { fin: j, cerrado: true, comentario: true };
                    }
                } else if anidados && b[j] == b'/' && b.get(j + 1) == Some(&b'*') {
                    nivel += 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            Trozo::Saltar { fin: s.len(), cerrado: false, comentario: true }
        }
        b'\'' => {
            // E'…' de PostgreSQL admite escapes con barra invertida.
            let e_prefijo = dialecto == Dialecto::Postgres
                && i > 0
                && matches!(b[i - 1], b'E' | b'e')
                && (i < 2 || !es_letra_id(b[i - 2]));
            cerrar_comilla(s, i, b'\'', mysql || e_prefijo)
        }
        b'"' => cerrar_comilla(s, i, b'"', mysql),
        b'`' if mysql || dialecto == Dialecto::Sqlite => cerrar_comilla(s, i, b'`', false),
        b'[' if matches!(dialecto, Dialecto::SqlServer | Dialecto::Sqlite) => cerrar_comilla(s, i, b']', false),
        b'$' if dialecto == Dialecto::Postgres && (i == 0 || !es_letra_id(b[i - 1])) => {
            // $etiqueta$ … $etiqueta$
            let mut j = i + 1;
            while j < b.len() && es_letra_id(b[j]) && b[j] < 0x80 {
                j += 1;
            }
            if j < b.len() && b[j] == b'$' && (j == i + 1 || !b[i + 1].is_ascii_digit()) {
                let etiqueta = &s[i..=j];
                match s[j + 1..].find(etiqueta) {
                    Some(p) => Trozo::Saltar { fin: j + 1 + p + etiqueta.len(), cerrado: true, comentario: false },
                    None => Trozo::Saltar { fin: s.len(), cerrado: false, comentario: false },
                }
            } else {
                Trozo::Codigo
            }
        }
        _ => Trozo::Codigo,
    }
}

fn cerrar_comilla(s: &str, i: usize, cierre: u8, barra: bool) -> Trozo {
    let b = s.as_bytes();
    let mut j = i + 1;
    while j < b.len() {
        if barra && b[j] == b'\\' {
            j += 2;
            continue;
        }
        if b[j] == cierre {
            if b.get(j + 1) == Some(&cierre) {
                j += 2;
                continue;
            }
            return Trozo::Saltar { fin: j + 1, cerrado: true, comentario: false };
        }
        j += 1;
    }
    Trozo::Saltar { fin: s.len(), cerrado: false, comentario: false }
}

fn es_letra_id(c: u8) -> bool {
    c == b'_' || c.is_ascii_alphanumeric() || c >= 0x80
}

/// Byte donde empieza el primer texto, identificador o comentario sin
/// cerrar, si lo hay.
fn sin_cerrar(dialecto: Dialecto, s: &str) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        match trozo_en(dialecto, s, i) {
            Trozo::Saltar { fin, cerrado, .. } => {
                if !cerrado {
                    return Some(i);
                }
                i = fin.max(i + 1);
            }
            Trozo::Codigo => i += 1,
        }
        while i < s.len() && !s.is_char_boundary(i) {
            i += 1;
        }
    }
    None
}

/// Estado de la división en sentencias.
struct Divisor<'a> {
    d: Dialecto,
    s: &'a str,
    mapa: MapaPosiciones<'a>,
    r: Vec<Sentencia>,
    /// Inicio de la sentencia en curso.
    inicio: usize,
    /// La sentencia en curso tiene algo más que espacios y comentarios.
    con_codigo: bool,
    delimitador: String,
    /// Primeras palabras de la sentencia en curso (en mayúsculas).
    palabras: Vec<String>,
    /// Profundidad de bloques BEGIN/CASE … END.
    bloques: i32,
    /// La sentencia es una rutina o disparador (los `;` del cuerpo no
    /// separan mientras haya bloques abiertos).
    rutina: bool,
    /// SQL Server: el resto del lote va entero hasta GO.
    lote_entero: bool,
    /// SQL Server: primera sentencia del lote en curso (para GO n).
    lote_desde: usize,
}

impl<'a> Divisor<'a> {
    fn new(d: Dialecto, s: &'a str) -> Self {
        Divisor {
            d,
            s,
            mapa: MapaPosiciones::new(s),
            r: Vec::new(),
            inicio: 0,
            con_codigo: false,
            delimitador: ";".into(),
            palabras: Vec::new(),
            bloques: 0,
            rutina: false,
            lote_entero: false,
            lote_desde: 0,
        }
    }

    fn cerrar(&mut self, fin: usize) {
        if self.con_codigo {
            let bruto = &self.s[self.inicio..fin];
            let a = self.inicio + (bruto.len() - bruto.trim_start().len());
            let texto = bruto.trim();
            let b = a + texto.len();
            self.r.push(Sentencia { texto: texto.to_string(), rango: a..b, posicion: self.mapa.posicion(a) });
        }
        self.con_codigo = false;
        self.palabras.clear();
        self.bloques = 0;
        self.rutina = false;
    }

    fn dividir(mut self) -> Vec<Sentencia> {
        let s = self.s;
        let b = s.as_bytes();
        let mysql = matches!(self.d, Dialecto::MySql | Dialecto::MariaDb);
        let mut i = 0;
        let mut inicio_linea = true;
        while i < b.len() {
            if inicio_linea {
                inicio_linea = false;
                let fin_linea = s[i..].find('\n').map_or(s.len(), |p| i + p);
                let recortada = s[i..fin_linea].trim();
                if mysql && empieza_palabra(recortada, "DELIMITER") {
                    let nuevo = recortada[9..].split_whitespace().next().unwrap_or("");
                    if !nuevo.is_empty() {
                        self.cerrar(i);
                        self.delimitador = nuevo.to_string();
                        i = (fin_linea + 1).min(s.len());
                        self.inicio = i;
                        inicio_linea = true;
                        continue;
                    }
                }
                if self.d == Dialecto::SqlServer
                    && let Some(veces) = linea_go(recortada)
                {
                    self.cerrar(i);
                    let lote: Vec<Sentencia> = self.r[self.lote_desde..].to_vec();
                    for _ in 1..veces {
                        self.r.extend(lote.iter().cloned());
                    }
                    self.lote_desde = self.r.len();
                    self.lote_entero = false;
                    i = (fin_linea + 1).min(s.len());
                    self.inicio = i;
                    inicio_linea = true;
                    continue;
                }
            }
            // Separador.
            if self.delimitador != ";" {
                if s[i..].starts_with(self.delimitador.as_str()) {
                    self.cerrar(i);
                    i += self.delimitador.len();
                    self.inicio = i;
                    continue;
                }
            } else if b[i] == b';' && !(self.rutina && self.bloques > 0) && !self.lote_entero {
                self.cerrar(i);
                i += 1;
                self.inicio = i;
                continue;
            }
            if let Trozo::Saltar { fin, comentario, .. } = trozo_en(self.d, s, i) {
                if !comentario {
                    self.con_codigo = true;
                }
                // Un comentario `--` acaba justo antes del salto de línea; el
                // resto (textos con saltos dentro) no cambia el inicio de
                // línea: GO y DELIMITER deben ir solos en su línea.
                i = fin.max(i + 1);
                continue;
            }
            let c = b[i];
            if c == b'\n' {
                inicio_linea = true;
                i += 1;
                continue;
            }
            if c.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            self.con_codigo = true;
            let separada = i == 0 || !(es_letra_id(b[i - 1]) || b[i - 1] == b'$' || b[i - 1] == b'@');
            if es_letra_id(c) && !c.is_ascii_digit() && separada {
                let mut j = i;
                while j < b.len() && (es_letra_id(b[j]) || b[j] == b'$') {
                    j += 1;
                }
                let palabra = s[i..j].to_ascii_uppercase();
                self.palabra(&palabra, j);
                i = j;
                continue;
            }
            i += 1;
            while i < b.len() && !s.is_char_boundary(i) {
                i += 1;
            }
        }
        self.cerrar(s.len());
        self.r
    }

    /// Procesa una palabra de código que acaba en `fin`.
    fn palabra(&mut self, p: &str, fin: usize) {
        if self.palabras.len() < 12 {
            self.palabras.push(p.to_string());
            if self.palabras.len() >= 2 && !self.rutina {
                self.rutina = es_rutina(self.d, &self.palabras);
                if self.rutina && self.d == Dialecto::SqlServer {
                    self.lote_entero = true;
                }
            }
        }
        if self.d == Dialecto::SqlServer {
            match p {
                "DECLARE" => self.lote_entero = true,
                "BEGIN" => {
                    let sig = siguiente_palabra(self.d, self.s, fin);
                    if !matches!(sig.as_str(), "TRAN" | "TRANSACTION" | "DISTRIBUTED" | "DIALOG" | "CONVERSATION") {
                        self.bloques += 1;
                        self.rutina = true;
                    }
                }
                "CASE" if self.bloques > 0 => self.bloques += 1,
                "END" => self.bloques = (self.bloques - 1).max(0),
                _ => {}
            }
            return;
        }
        if !self.rutina {
            return;
        }
        match p {
            "BEGIN" => self.bloques += 1,
            "CASE" if self.bloques > 0 => self.bloques += 1,
            "END" => {
                let sig = siguiente_palabra(self.d, self.s, fin);
                if !matches!(sig.as_str(), "IF" | "LOOP" | "WHILE" | "REPEAT" | "FOR") {
                    self.bloques = (self.bloques - 1).max(0);
                }
            }
            _ => {}
        }
    }
}

/// ¿La sentencia que empieza con estas palabras define una rutina,
/// disparador o evento (o una vista en SQL Server)?
fn es_rutina(d: Dialecto, palabras: &[String]) -> bool {
    let primera = palabras[0].as_str();
    if primera != "CREATE" && primera != "ALTER" {
        return false;
    }
    // DEFINER = x, OR REPLACE, TEMP… pueden ir antes de lo que se crea.
    for p in &palabras[1..] {
        match p.as_str() {
            "TRIGGER" | "PROCEDURE" | "PROC" | "FUNCTION" | "EVENT" => return true,
            "VIEW" => return d == Dialecto::SqlServer,
            "TABLE" | "INDEX" | "SCHEMA" | "DATABASE" | "SEQUENCE" | "TYPE" | "USER" | "ROLE" => return false,
            _ => {}
        }
    }
    false
}

/// Siguiente palabra de código (en mayúsculas) a partir de `desde`,
/// saltando espacios y comentarios.
fn siguiente_palabra(d: Dialecto, s: &str, desde: usize) -> String {
    let b = s.as_bytes();
    let mut i = desde;
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match trozo_en(d, s, i) {
            Trozo::Saltar { fin, comentario: true, .. } => {
                i = fin;
                continue;
            }
            Trozo::Saltar { .. } => return String::new(),
            Trozo::Codigo => {}
        }
        let mut j = i;
        while j < b.len() && es_letra_id(b[j]) {
            j += 1;
        }
        return s[i..j].to_ascii_uppercase();
    }
    String::new()
}

fn empieza_palabra(linea: &str, palabra: &str) -> bool {
    linea.len() > palabra.len()
        && linea.is_char_boundary(palabra.len())
        && linea[..palabra.len()].eq_ignore_ascii_case(palabra)
        && linea.as_bytes()[palabra.len()].is_ascii_whitespace()
}

/// Si la línea (recortada) es `GO`, `GO n` o `GO -- comentario`, devuelve
/// cuántas veces se ejecuta el lote.
fn linea_go(linea: &str) -> Option<u32> {
    let linea = match linea.find("--") {
        Some(p) => linea[..p].trim_end(),
        None => linea,
    };
    if linea.len() < 2 || !linea.is_char_boundary(2) || !linea[..2].eq_ignore_ascii_case("GO") {
        return None;
    }
    if linea.len() > 2 && !linea.as_bytes()[2].is_ascii_whitespace() {
        return None;
    }
    let resto = linea[2..].trim();
    if resto.is_empty() {
        return Some(1);
    }
    resto.parse::<u32>().ok().map(|n| n.clamp(1, 10_000))
}

#[cfg(test)]
pub(crate) mod pruebas {
    /// Generador pseudoaleatorio determinista para las pruebas de
    /// propiedades (xorshift).
    pub(crate) struct Azar(u64);

    impl Azar {
        pub(crate) fn new(semilla: u64) -> Self {
            Azar(semilla.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407) | 1)
        }
        pub(crate) fn sig(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        pub(crate) fn hasta(&mut self, n: usize) -> usize {
            (self.sig() % n.max(1) as u64) as usize
        }
        pub(crate) fn moneda(&mut self) -> bool {
            self.sig() & 1 == 1
        }
        pub(crate) fn elegir<T: Clone>(&mut self, v: &[T]) -> T {
            v[self.hasta(v.len())].clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pruebas::Azar;
    use super::*;

    fn textos(d: Dialecto, s: &str) -> Vec<String> {
        dividir_sentencias(d, s).into_iter().map(|x| x.texto).collect()
    }

    #[test]
    fn tokens_con_rangos() {
        let sql = "SELECT \"Año\", n FROM t -- fin\nWHERE x = 'ñ'";
        let t = tokenizar(Dialecto::Postgres, sql).unwrap();
        let unido: String = t.iter().map(|x| x.texto.as_str()).collect();
        assert_eq!(unido, sql);
        for x in &t {
            assert_eq!(&sql[x.rango.clone()], x.texto);
        }
        let citado = t.iter().find(|x| x.clase == ClaseToken::IdentificadorCitado).unwrap();
        assert_eq!(citado.valor, "Año");
        assert!(t.iter().any(|x| x.clase == ClaseToken::Comentario));
        let texto = t.iter().find(|x| x.clase == ClaseToken::Texto).unwrap();
        assert_eq!(texto.valor, "ñ");
        assert_eq!(texto.posicion.linea, 2);
    }

    #[test]
    fn error_en_espanol() {
        let e = tokenizar(Dialecto::Sqlite, "SELECT 'sin cerrar").unwrap_err();
        assert!(e.to_string().contains("comillas"), "{e}");
        match e {
            Error::Sintaxis { posicion, rango, .. } => {
                assert_eq!(posicion, Posicion { linea: 1, columna: 8 });
                assert_eq!(rango, Some(7..18));
            }
            otro => panic!("{otro:?}"),
        }
    }

    #[test]
    fn tolerante_cubre_todo_el_texto() {
        for (d, sql) in [
            (Dialecto::Sqlite, "SELECT a, 'sin cerrar FROM t"),
            (Dialecto::Postgres, "SELECT 1 /* comentario"),
            (Dialecto::MySql, "SELECT `col FROM t"),
            (Dialecto::SqlServer, "SELECT [col FROM t"),
            (Dialecto::Postgres, "SELECT \"Año"),
            (Dialecto::Postgres, "SELECT $$ cuerpo"),
            (Dialecto::MySql, "SELECT 'ñandú"),
        ] {
            let t = tokenizar_tolerante(d, sql);
            let unido: String = t.iter().map(|x| x.texto.as_str()).collect();
            assert_eq!(unido, sql, "{d}");
            for x in &t {
                assert_eq!(&sql[x.rango.clone()], x.texto);
            }
            assert!(t.iter().any(|x| x.es("SELECT")));
        }
        let t = tokenizar_tolerante(Dialecto::Sqlite, "SELECT a FROM t WHERE x = 'ab");
        let ultimo = t.last().unwrap();
        assert_eq!(ultimo.clase, ClaseToken::Texto);
        assert_eq!(ultimo.valor, "ab");
        let t = tokenizar_tolerante(Dialecto::Postgres, "SELECT \"Cli");
        assert_eq!(t.last().unwrap().clase, ClaseToken::IdentificadorCitado);
        assert_eq!(t.last().unwrap().valor, "Cli");
    }

    #[test]
    fn divide_por_punto_y_coma() {
        let s = "SELECT 1; SELECT ';' -- ;\n; /* ; */ SELECT \"a;b\";\n\n";
        assert_eq!(textos(Dialecto::Postgres, s), vec!["SELECT 1", "SELECT ';' -- ;", "/* ; */ SELECT \"a;b\""]);
        let v = dividir_sentencias(Dialecto::Postgres, "  SELECT 1;\nSELECT 2");
        assert_eq!(v[0].rango, 2..10);
        assert_eq!(v[1].posicion, Posicion { linea: 2, columna: 1 });
        // Solo comentarios: no es una sentencia.
        assert!(dividir_sentencias(Dialecto::Sqlite, "-- nada\n/* nada */ ;").is_empty());
    }

    #[test]
    fn dolar_de_postgres() {
        let s = "CREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1; END; $$ LANGUAGE plpgsql;\nSELECT f();\n\
                 DO $cuerpo$ BEGIN PERFORM 1; END $cuerpo$; SELECT $1";
        let v = textos(Dialecto::Postgres, s);
        assert_eq!(v.len(), 4, "{v:?}");
        assert!(v[0].ends_with("LANGUAGE plpgsql"));
        assert_eq!(v[1], "SELECT f()");
        assert_eq!(v[3], "SELECT $1");
    }

    #[test]
    fn disparador_de_sqlite() {
        let s = "CREATE TRIGGER t AFTER INSERT ON a BEGIN\n  UPDATE b SET n = n + 1;\n  \
                 SELECT CASE WHEN 1 THEN 2 END;\nEND;\nBEGIN;\nINSERT INTO a VALUES (1);\nCOMMIT;";
        let v = textos(Dialecto::Sqlite, s);
        assert_eq!(v.len(), 4, "{v:?}");
        assert!(v[0].starts_with("CREATE TRIGGER") && v[0].ends_with("END"));
        assert_eq!(v[1], "BEGIN");
        assert_eq!(v[3], "COMMIT");
    }

    #[test]
    fn delimiter_de_mysql() {
        let s = "DELIMITER //\nCREATE PROCEDURE p()\nBEGIN\n  SELECT 1;\n  SELECT 2;\nEND //\nDELIMITER ;\nCALL p();\nSELECT 3;";
        let v = textos(Dialecto::MySql, s);
        assert_eq!(v.len(), 3, "{v:?}");
        assert!(v[0].starts_with("CREATE PROCEDURE") && v[0].ends_with("END"));
        assert_eq!(v[1], "CALL p()");
        assert_eq!(v[2], "SELECT 3");
        // Con $$ como delimitador.
        let s = "DELIMITER $$\nCREATE TRIGGER x BEFORE INSERT ON t FOR EACH ROW BEGIN SET NEW.a = 1; END$$\nDELIMITER ;";
        let v = textos(Dialecto::MariaDb, s);
        assert_eq!(v.len(), 1, "{v:?}");
        // Sin DELIMITER, el BEGIN … END de una rutina también se respeta.
        let s = "CREATE PROCEDURE p() BEGIN IF 1 THEN SELECT 1; END IF; SELECT 2; END; SELECT 3";
        let v = textos(Dialecto::MySql, s);
        assert_eq!(v.len(), 2, "{v:?}");
        // # es comentario en MySQL y la barra invertida escapa en los textos.
        assert_eq!(textos(Dialecto::MySql, "SELECT 1 # ;\n;SELECT 'a\\';b'"), vec!["SELECT 1 # ;", "SELECT 'a\\';b'"]);
    }

    #[test]
    fn go_de_sql_server() {
        let s = "CREATE PROCEDURE p AS\nBEGIN\n  SELECT 1;\n  SELECT 2;\nEND\nGO\nSELECT [a;b] FROM t; SELECT 2\ngo 3\n\
                 DECLARE @x int = 1;\nSELECT @x;\nGO -- fin\nBEGIN TRAN; UPDATE t SET a = 1; COMMIT;";
        let v = textos(Dialecto::SqlServer, s);
        assert!(v[0].starts_with("CREATE PROCEDURE") && v[0].ends_with("END"), "{v:?}");
        assert_eq!(
            &v[1..7],
            &["SELECT [a;b] FROM t", "SELECT 2", "SELECT [a;b] FROM t", "SELECT 2", "SELECT [a;b] FROM t", "SELECT 2"]
        );
        assert_eq!(v[7], "DECLARE @x int = 1;\nSELECT @x;");
        assert_eq!(&v[8..], &["BEGIN TRAN", "UPDATE t SET a = 1", "COMMIT"]);
        // «GO» dentro de una línea o como parte de otra palabra no separa.
        let v = textos(Dialecto::SqlServer, "SELECT 1 AS go\nGOTO etiqueta");
        assert_eq!(v.len(), 1);
        // En otros dialectos GO no significa nada.
        assert_eq!(textos(Dialecto::Postgres, "SELECT 1\nGO\nSELECT 2").len(), 1);
    }

    #[test]
    fn bloque_if_de_sql_server() {
        let v = textos(Dialecto::SqlServer, "IF 1 = 1\nBEGIN\n  PRINT 'a';\n  PRINT 'b';\nEND;\nSELECT 1;");
        assert_eq!(v.len(), 2, "{v:?}");
        let v = textos(Dialecto::SqlServer, "SELECT CASE WHEN a = 1 THEN 'x' END AS c FROM t; SELECT 2;");
        assert_eq!(v.len(), 2, "{v:?}");
    }

    #[test]
    fn sentencia_del_cursor() {
        let s = "SELECT 1;\nSELECT 2;\n\nSELECT 3";
        assert_eq!(sentencia_en(Dialecto::Sqlite, s, 3).unwrap().texto, "SELECT 1");
        assert_eq!(sentencia_en(Dialecto::Sqlite, s, 12).unwrap().texto, "SELECT 2");
        assert_eq!(sentencia_en(Dialecto::Sqlite, s, 20).unwrap().texto, "SELECT 2");
        assert_eq!(sentencia_en(Dialecto::Sqlite, s, s.len()).unwrap().texto, "SELECT 3");
    }

    #[test]
    fn mapa_de_posiciones() {
        let s = "ab\nñu x\n";
        let m = MapaPosiciones::new(s);
        assert_eq!(m.byte(2, 2), 5);
        assert_eq!(m.posicion(5), Posicion { linea: 2, columna: 2 });
        assert_eq!(m.posicion(s.len()), Posicion { linea: 3, columna: 1 });
    }

    #[test]
    fn propiedad_dividir_conserva_el_texto() {
        // Cada rango apunta a su texto, no se solapan y fuera de ellos solo
        // quedan separadores, espacios y comentarios.
        let piezas = [
            "SELECT 1",
            "SELECT 'a;b'",
            "UPDATE t SET a = 'x''y'",
            "-- comentario ;\n",
            "/* ; */",
            "\n",
            "  ",
            "INSERT INTO \"t;\" VALUES (1)",
            "SELECT ñ FROM año",
            "CREATE TRIGGER x AFTER INSERT ON a BEGIN SELECT 1; END",
        ];
        let mut azar = Azar::new(7);
        for d in Dialecto::TODOS {
            for _ in 0..300 {
                let n = 1 + azar.hasta(6);
                let mut script = String::new();
                for _ in 0..n {
                    script.push_str(azar.elegir(&piezas));
                    script.push_str(if azar.moneda() { ";" } else { ";\n" });
                }
                let v = dividir_sentencias(d, &script);
                let mut fin_anterior = 0;
                for s in &v {
                    assert_eq!(&script[s.rango.clone()], s.texto, "{d}: {script:?}");
                    assert!(s.rango.start >= fin_anterior, "{d}: {script:?}");
                    assert_eq!(s.texto, s.texto.trim());
                    fin_anterior = s.rango.end;
                }
                let mut resto = String::new();
                let mut desde = 0;
                for s in &v {
                    resto.push_str(&script[desde..s.rango.start]);
                    resto.push(' ');
                    desde = s.rango.end;
                }
                resto.push_str(&script[desde..]);
                for t in tokenizar_tolerante(d, &resto) {
                    assert!(t.es_relleno() || t.texto == ";", "{d}: sobra {:?} en {script:?}", t.texto);
                }
            }
        }
    }

    #[test]
    fn propiedad_tolerante_nunca_falla() {
        let trozos =
            ["SELECT", " ", "'", "\"", "`", "[", "]", "/*", "*/", "--", "\n", "$$", "a", "ñ", "(", ")", ";", "1.5", "€", "#"];
        let mut azar = Azar::new(11);
        for d in Dialecto::TODOS {
            for _ in 0..400 {
                let mut s = String::new();
                for _ in 0..azar.hasta(12) {
                    s.push_str(azar.elegir(&trozos));
                }
                let t = tokenizar_tolerante(d, &s);
                let unido: String = t.iter().map(|x| x.texto.as_str()).collect();
                assert_eq!(unido, s, "{d}");
                for x in &t {
                    assert_eq!(&s[x.rango.clone()], x.texto);
                }
                for st in dividir_sentencias(d, &s) {
                    assert_eq!(&s[st.rango.clone()], st.texto);
                }
            }
        }
    }
}
