//! Importación y exportación de datos: CSV, JSON, JSON por líneas, Excel
//! (`.xlsx`, con la característica `excel`) e INSERT SQL.
//!
//! Exportar va siempre en streaming: el origen es una ejecución (consulta o
//! tabla entera) y cada lote se escribe en cuanto llega, así que se pueden
//! exportar tablas que no caben en memoria. Importar lee el archivo por
//! lotes y los inserta con sentencias preparadas dentro de una
//! transacción por lote.

use std::io::Write;
use std::path::{Path, PathBuf};

use dbcontroler_sql::{Dialecto, RefTabla};
use serde::{Deserialize, Serialize};

use crate::valor::{Columna, Fila, TipoLogico, Valor};
use crate::{Error, Result};

/// Formato de archivo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Formato {
    Csv,
    /// Un array de objetos.
    Json,
    /// Un objeto por línea (NDJSON).
    JsonLineas,
    /// Hoja de cálculo `.xlsx` (característica `excel`).
    Excel,
    /// Sentencias INSERT.
    SqlInsert,
}

impl Formato {
    pub fn extension(self) -> &'static str {
        match self {
            Formato::Csv => "csv",
            Formato::Json => "json",
            Formato::JsonLineas => "jsonl",
            Formato::Excel => "xlsx",
            Formato::SqlInsert => "sql",
        }
    }

    /// Deduce el formato por la extensión.
    pub fn por_extension(ruta: &Path) -> Option<Formato> {
        match ruta.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "csv" | "tsv" | "txt" => Some(Formato::Csv),
            "json" => Some(Formato::Json),
            "jsonl" | "ndjson" => Some(Formato::JsonLineas),
            "xlsx" | "xlsm" | "xls" | "ods" => Some(Formato::Excel),
            "sql" => Some(Formato::SqlInsert),
            _ => None,
        }
    }
}

/// Opciones de CSV.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpcionesCsv {
    pub separador: u8,
    pub comillas: u8,
    pub cabecera: bool,
    /// Texto que representa NULL (vacío por defecto).
    pub nulo: String,
    /// BOM UTF-8 al principio (para que Excel lo abra bien).
    pub bom: bool,
    /// `\r\n` en vez de `\n`.
    pub crlf: bool,
}

impl Default for OpcionesCsv {
    fn default() -> Self {
        OpcionesCsv { separador: b',', comillas: b'"', cabecera: true, nulo: String::new(), bom: false, crlf: false }
    }
}

/// Cómo escribir los binarios en formatos de texto.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CodificacionBinario {
    #[default]
    Base64,
    Hex,
}

/// Opciones de exportación.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpcionesExportacion {
    pub formato: Formato,
    pub csv: OpcionesCsv,
    /// JSON con sangría.
    pub json_legible: bool,
    pub binario: CodificacionBinario,
    /// Formato `chrono` para fechas y horas (`None` = ISO 8601).
    pub formato_fecha: Option<String>,
    /// Tabla de los INSERT (por defecto, la de origen o `resultado`).
    pub tabla_insert: Option<RefTabla>,
    /// Filas por INSERT (multi-fila donde se admita).
    pub filas_por_insert: usize,
    /// Dialecto de los INSERT.
    pub dialecto: Dialecto,
    /// Nombre de la hoja en Excel.
    pub hoja: String,
}

impl OpcionesExportacion {
    pub fn new(formato: Formato, dialecto: Dialecto) -> Self {
        OpcionesExportacion {
            formato,
            csv: OpcionesCsv::default(),
            json_legible: false,
            binario: CodificacionBinario::Base64,
            formato_fecha: None,
            tabla_insert: None,
            filas_por_insert: 100,
            dialecto,
            hoja: "Datos".into(),
        }
    }
}

/// Escritor de filas en un formato.
pub trait EscritorFilas: Send {
    fn empezar(&mut self, columnas: &[Columna]) -> Result<()>;
    fn escribir(&mut self, filas: &[Fila]) -> Result<()>;
    /// Cierra el formato (`]` de JSON, guardar el libro de Excel…).
    fn terminar(self: Box<Self>) -> Result<()>;
}

/// Crea el escritor del formato sobre `destino`. Excel necesita además la
/// ruta (el libro se guarda al terminar): usar [`escritor_archivo`].
pub fn escritor(destino: Box<dyn Write + Send>, opciones: &OpcionesExportacion) -> Result<Box<dyn EscritorFilas>> {
    escritor_sobre(Box::new(SalidaSimple(destino)), opciones)
}

fn escritor_sobre(salida: Box<dyn Salida>, opciones: &OpcionesExportacion) -> Result<Box<dyn EscritorFilas>> {
    Ok(match opciones.formato {
        Formato::Csv => Box::new(EscritorCsv { salida: Some(salida), opciones: opciones.clone() }),
        Formato::Json | Formato::JsonLineas => Box::new(EscritorJson {
            salida,
            opciones: opciones.clone(),
            nombres: vec![],
            primera: true,
            lineas: opciones.formato == Formato::JsonLineas,
        }),
        Formato::SqlInsert => Box::new(EscritorInsert { salida, opciones: opciones.clone(), cabecera: String::new() }),
        Formato::Excel => return excel::escritor(salida, opciones),
    })
}

/// Crea el archivo (temporal + `rename` al terminar, para no dejar
/// archivos a medias si se cancela) y su escritor.
pub fn escritor_archivo(ruta: &Path, opciones: &OpcionesExportacion) -> Result<Box<dyn EscritorFilas>> {
    escritor_sobre(Box::new(ArchivoAtomico::crear(ruta)?), opciones)
}

// ───────────────────────────── Salidas ─────────────────────────────

/// Destino de un escritor: se cierra al terminar (vaciar el búfer y, en un
/// archivo, renombrar el temporal).
pub(crate) trait Salida: Write + Send {
    fn cerrar(self: Box<Self>) -> Result<()>;
}

struct SalidaSimple(Box<dyn Write + Send>);

impl Write for SalidaSimple {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl Salida for SalidaSimple {
    fn cerrar(mut self: Box<Self>) -> Result<()> {
        self.0.flush()?;
        Ok(())
    }
}

/// Archivo que se escribe en un temporal de la misma carpeta y se
/// renombra al terminar. Si se suelta sin terminar (error, cancelación),
/// el temporal se borra y el destino no se toca.
pub struct ArchivoAtomico {
    temporal: PathBuf,
    destino: PathBuf,
    w: Option<std::io::BufWriter<std::fs::File>>,
    escritos: u64,
}

impl ArchivoAtomico {
    pub fn crear(destino: &Path) -> Result<ArchivoAtomico> {
        let carpeta = match destino.parent() {
            Some(c) if !c.as_os_str().is_empty() => c.to_path_buf(),
            _ => PathBuf::from("."),
        };
        std::fs::create_dir_all(&carpeta)?;
        let nombre = destino.file_name().and_then(|n| n.to_str()).unwrap_or("exportacion");
        let temporal = carpeta.join(format!(".{nombre}.{}.{}.parcial", std::process::id(), uuid::Uuid::new_v4().simple()));
        let f = std::fs::OpenOptions::new().write(true).create_new(true).open(&temporal)?;
        Ok(ArchivoAtomico { temporal, destino: destino.to_path_buf(), w: Some(std::io::BufWriter::with_capacity(256 * 1024, f)), escritos: 0 })
    }

    /// Bytes escritos hasta ahora.
    pub fn escritos(&self) -> u64 {
        self.escritos
    }

    /// Vacía, sincroniza y pone el archivo en su sitio.
    pub fn terminar(mut self) -> Result<()> {
        if let Some(w) = self.w.take() {
            let f = w.into_inner().map_err(|e| e.into_error())?;
            f.sync_all()?;
        }
        std::fs::rename(&self.temporal, &self.destino)?;
        Ok(())
    }
}

impl Write for ArchivoAtomico {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.w.as_mut().ok_or_else(|| std::io::Error::other("archivo cerrado"))?.write(b)?;
        self.escritos += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self.w.as_mut() {
            Some(w) => w.flush(),
            None => Ok(()),
        }
    }
}

impl Salida for ArchivoAtomico {
    fn cerrar(self: Box<Self>) -> Result<()> {
        (*self).terminar()
    }
}

impl Drop for ArchivoAtomico {
    fn drop(&mut self) {
        if self.w.take().is_some() {
            let _ = std::fs::remove_file(&self.temporal);
        }
    }
}

// ───────────────────────────── Texto de los valores ─────────────────────────────

fn binario_texto(b: &[u8], c: CodificacionBinario) -> String {
    match c {
        CodificacionBinario::Base64 => {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(b)
        }
        CodificacionBinario::Hex => b.iter().map(|x| format!("{x:02x}")).collect(),
    }
}

/// Texto de un valor para CSV (sin comillas; NULL aparte).
fn texto_valor(v: &Valor, o: &OpcionesExportacion) -> String {
    let fecha = |f: &dyn Fn(&str) -> String, defecto: String| match &o.formato_fecha {
        Some(formato) => f(formato),
        None => defecto,
    };
    match v {
        Valor::Binario(b) => binario_texto(b, o.binario),
        Valor::Fecha(d) => fecha(&|f| d.format(f).to_string(), d.format("%Y-%m-%d").to_string()),
        Valor::FechaHora(d) => fecha(&|f| d.format(f).to_string(), d.format("%Y-%m-%dT%H:%M:%S%.f").to_string()),
        Valor::FechaHoraZona(d) => fecha(&|f| d.format(f).to_string(), d.to_rfc3339()),
        Valor::Hora(t) => fecha(&|f| t.format(f).to_string(), t.format("%H:%M:%S%.f").to_string()),
        Valor::Real(x) => x.to_string(),
        otro => otro.mostrar(),
    }
}

/// Valor como JSON. Los decimales van como texto para no perder precisión.
fn json_valor(v: &Valor, o: &OpcionesExportacion) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        Valor::Nulo => J::Null,
        Valor::Booleano(b) => J::Bool(*b),
        Valor::Entero(n) => J::from(*n),
        Valor::EnteroSinSigno(n) => J::from(*n),
        Valor::Real(x) => serde_json::Number::from_f64(*x).map(J::Number).unwrap_or(J::Null),
        Valor::Json(j) => (**j).clone(),
        Valor::Lista(l) => J::Array(l.iter().map(|x| json_valor(x, o)).collect()),
        otro => J::String(texto_valor(otro, o)),
    }
}

// ───────────────────────────── CSV ─────────────────────────────

struct EscritorCsv {
    salida: Option<Box<dyn Salida>>,
    opciones: OpcionesExportacion,
}

impl EscritorCsv {
    /// Escribe un registro. Cada campo va entre comillas si hace falta
    /// (separador, comillas, saltos de línea o espacios en los extremos) y
    /// también la cadena vacía y el texto igual al marcador de NULL: así un
    /// campo sin comillas igual al marcador es NULL y `""` es la cadena
    /// vacía.
    fn registro(&mut self, campos: &[(String, bool)]) -> Result<()> {
        let c = &self.opciones.csv;
        let (sep, q) = (c.separador as char, c.comillas as char);
        let mut linea = String::new();
        for (i, (t, nulo)) in campos.iter().enumerate() {
            if i > 0 {
                linea.push(sep);
            }
            let citar = !nulo
                && (t.is_empty()
                    || *t == c.nulo
                    || t.contains([sep, q, '\n', '\r'])
                    || t.starts_with([' ', '\t'])
                    || t.ends_with([' ', '\t']));
            if citar {
                linea.push(q);
                for ch in t.chars() {
                    if ch == q {
                        linea.push(q);
                    }
                    linea.push(ch);
                }
                linea.push(q);
            } else {
                linea.push_str(t);
            }
        }
        linea.push_str(if c.crlf { "\r\n" } else { "\n" });
        let salida = self.salida.as_mut().ok_or_else(|| Error::Interno("escritor CSV cerrado".into()))?;
        salida.write_all(linea.as_bytes())?;
        Ok(())
    }
}

impl EscritorFilas for EscritorCsv {
    fn empezar(&mut self, columnas: &[Columna]) -> Result<()> {
        let c = self.opciones.csv.clone();
        if c.bom {
            let salida = self.salida.as_mut().ok_or_else(|| Error::Interno("escritor CSV cerrado".into()))?;
            salida.write_all(b"\xEF\xBB\xBF")?;
        }
        if c.cabecera {
            let campos: Vec<(String, bool)> = columnas.iter().map(|c| (c.nombre.clone(), false)).collect();
            self.registro(&campos)?;
        }
        Ok(())
    }

    fn escribir(&mut self, filas: &[Fila]) -> Result<()> {
        for f in filas {
            let campos: Vec<(String, bool)> = f
                .iter()
                .map(|v| if v.es_nulo() { (self.opciones.csv.nulo.clone(), true) } else { (texto_valor(v, &self.opciones), false) })
                .collect();
            self.registro(&campos)?;
        }
        Ok(())
    }

    fn terminar(self: Box<Self>) -> Result<()> {
        let salida = self.salida.ok_or_else(|| Error::Interno("escritor CSV vacío".into()))?;
        salida.cerrar()
    }
}

/// Lector de registros CSV que recuerda si cada campo iba entre comillas
/// (para distinguir `""`, la cadena vacía, de un campo vacío, NULL).
pub(crate) struct RegistrosCsv<R: std::io::BufRead> {
    entrada: R,
    separador: u8,
    comillas: u8,
}

impl<R: std::io::BufRead> RegistrosCsv<R> {
    pub(crate) fn new(entrada: R, separador: u8, comillas: u8) -> Self {
        RegistrosCsv { entrada, separador, comillas }
    }

    /// Siguiente registro: campos en bytes y si iban entre comillas.
    pub(crate) fn siguiente(&mut self) -> Result<Option<Vec<(Vec<u8>, bool)>>> {
        let mut campos = Vec::new();
        let mut campo = Vec::new();
        let mut citado = false;
        let mut dentro = false;
        let mut leido = false;
        loop {
            let (b, n) = {
                let buf = self.entrada.fill_buf()?;
                if buf.is_empty() {
                    break;
                }
                (buf[0], 1)
            };
            self.entrada.consume(n);
            leido = true;
            if dentro {
                if b == self.comillas {
                    // Comilla doblada o fin del texto citado.
                    let siguiente = self.entrada.fill_buf()?.first().copied();
                    if siguiente == Some(self.comillas) {
                        self.entrada.consume(1);
                        campo.push(b);
                    } else {
                        dentro = false;
                    }
                } else {
                    campo.push(b);
                }
                continue;
            }
            if b == self.comillas && campo.is_empty() && !citado {
                dentro = true;
                citado = true;
            } else if b == self.separador {
                campos.push((std::mem::take(&mut campo), citado));
                citado = false;
            } else if b == b'\n' {
                break;
            } else if b == b'\r' {
                if self.entrada.fill_buf()?.first() == Some(&b'\n') {
                    self.entrada.consume(1);
                }
                break;
            } else {
                campo.push(b);
            }
        }
        if !leido {
            return Ok(None);
        }
        campos.push((campo, citado));
        Ok(Some(campos))
    }
}



// ───────────────────────────── JSON ─────────────────────────────

struct EscritorJson {
    salida: Box<dyn Salida>,
    opciones: OpcionesExportacion,
    nombres: Vec<String>,
    primera: bool,
    lineas: bool,
}

impl EscritorFilas for EscritorJson {
    fn empezar(&mut self, columnas: &[Columna]) -> Result<()> {
        // Las claves se escriben a mano para conservar el orden de las
        // columnas.
        self.nombres = columnas.iter().map(|c| serde_json::to_string(&c.nombre).unwrap_or_else(|_| "\"?\"".into())).collect();
        if !self.lineas {
            self.salida.write_all(b"[")?;
        }
        Ok(())
    }

    fn escribir(&mut self, filas: &[Fila]) -> Result<()> {
        let legible = self.opciones.json_legible && !self.lineas;
        let mut t = String::new();
        for f in filas {
            if !self.lineas {
                t.push_str(if self.primera { "\n" } else { ",\n" });
            }
            self.primera = false;
            t.push_str(if legible { "  {\n" } else { "{" });
            for (i, (n, v)) in self.nombres.iter().zip(f.iter()).enumerate() {
                if i > 0 {
                    t.push_str(if legible { ",\n" } else { "," });
                }
                if legible {
                    t.push_str("    ");
                }
                t.push_str(n);
                t.push_str(if legible { ": " } else { ":" });
                let j = json_valor(v, &self.opciones);
                t.push_str(&serde_json::to_string(&j).map_err(|e| Error::Formato(e.to_string()))?);
            }
            t.push_str(if legible { "\n  }" } else { "}" });
            if self.lineas {
                t.push('\n');
            }
        }
        self.salida.write_all(t.as_bytes())?;
        Ok(())
    }

    fn terminar(mut self: Box<Self>) -> Result<()> {
        if !self.lineas {
            self.salida.write_all(if self.primera { b"]\n" as &[u8] } else { b"\n]\n" })?;
        }
        self.salida.cerrar()
    }
}

// ───────────────────────────── INSERT ─────────────────────────────

struct EscritorInsert {
    salida: Box<dyn Salida>,
    opciones: OpcionesExportacion,
    cabecera: String,
}

impl EscritorFilas for EscritorInsert {
    fn empezar(&mut self, columnas: &[Columna]) -> Result<()> {
        let d = self.opciones.dialecto;
        let tabla = self.opciones.tabla_insert.clone().unwrap_or_else(|| RefTabla::new(None, "resultado"));
        let cols: Vec<String> = columnas.iter().map(|c| d.citar(&c.nombre)).collect();
        self.cabecera = format!("INSERT INTO {} ({}) VALUES", tabla.sql(d), cols.join(", "));
        // Los literales llevan la barra invertida escapada: que se lean así
        // aunque la sesión que los ejecute tenga NO_BACKSLASH_ESCAPES.
        if matches!(d, Dialecto::MySql | Dialecto::MariaDb) {
            self.salida.write_all(b"SET SESSION sql_mode = REPLACE(@@SESSION.sql_mode, 'NO_BACKSLASH_ESCAPES', '');\n")?;
        }
        Ok(())
    }

    fn escribir(&mut self, filas: &[Fila]) -> Result<()> {
        let d = self.opciones.dialecto;
        let maximo = self.opciones.filas_por_insert.clamp(1, if d == Dialecto::SqlServer { 1000 } else { usize::MAX });
        let mut t = String::new();
        for trozo in filas.chunks(maximo) {
            t.push_str(&self.cabecera);
            for (i, f) in trozo.iter().enumerate() {
                t.push_str(if i == 0 { "\n  (" } else { ",\n  (" });
                let v: Vec<String> = f.iter().map(|x| crate::edicion::literal(d, x)).collect();
                t.push_str(&v.join(", "));
                t.push(')');
            }
            t.push_str(";\n");
        }
        self.salida.write_all(t.as_bytes())?;
        Ok(())
    }

    fn terminar(self: Box<Self>) -> Result<()> {
        self.salida.cerrar()
    }
}

// ───────────────────────────── Excel ─────────────────────────────

/// Días de Excel (desde 1899-12-30) de una fecha y hora.
pub(crate) fn serie_excel(d: chrono::NaiveDateTime) -> f64 {
    let base = chrono::NaiveDate::from_ymd_opt(1899, 12, 30).expect("fecha válida").and_time(chrono::NaiveTime::MIN);
    // Con microsegundos (las fechas de Excel no pasan del año 9999).
    let us = (d - base).num_microseconds().unwrap_or(i64::MAX) as f64;
    us / 86_400_000_000.0
}

/// Fecha y hora de un número de serie de Excel.
pub(crate) fn desde_serie_excel(x: f64) -> Option<chrono::NaiveDateTime> {
    let base = chrono::NaiveDate::from_ymd_opt(1899, 12, 30)?.and_time(chrono::NaiveTime::MIN);
    let us = (x * 86_400_000_000.0).round() as i64;
    base.checked_add_signed(chrono::Duration::microseconds(us))
}

#[cfg(feature = "excel")]
mod excel {
    use super::*;
    use rust_xlsxwriter::{Format, Workbook};

    /// Filas por hoja (límite de Excel menos la cabecera).
    const FILAS_HOJA: u32 = 1_048_575;

    pub(super) struct EscritorExcel {
        libro: Workbook,
        salida: Box<dyn Salida>,
        opciones: OpcionesExportacion,
        columnas: Vec<String>,
        fila: u32,
        hojas: u32,
        negrita: Format,
        formato_fecha: Format,
        formato_fecha_hora: Format,
        formato_hora: Format,
    }

    pub(super) fn escritor(salida: Box<dyn Salida>, opciones: &OpcionesExportacion) -> Result<Box<dyn EscritorFilas>> {
        Ok(Box::new(EscritorExcel {
            libro: Workbook::new(),
            salida,
            opciones: opciones.clone(),
            columnas: vec![],
            fila: 0,
            hojas: 0,
            negrita: Format::new().set_bold(),
            formato_fecha: Format::new().set_num_format("yyyy-mm-dd"),
            formato_fecha_hora: Format::new().set_num_format("yyyy-mm-dd hh:mm:ss"),
            formato_hora: Format::new().set_num_format("hh:mm:ss"),
        }))
    }

    fn error_xlsx(e: rust_xlsxwriter::XlsxError) -> Error {
        Error::Formato(format!("Excel: {e}"))
    }

    impl EscritorExcel {
        fn hoja_nueva(&mut self) -> Result<()> {
            self.hojas += 1;
            let nombre = if self.hojas == 1 { self.opciones.hoja.clone() } else { format!("{} ({})", self.opciones.hoja, self.hojas) };
            let negrita = self.negrita.clone();
            let columnas = self.columnas.clone();
            let h = self.libro.add_worksheet_with_constant_memory().map_err(error_xlsx)?;
            // Excel limita el nombre a 31 caracteres.
            let nombre: String = nombre.chars().filter(|c| !"[]:*?/\\".contains(*c)).take(31).collect();
            h.set_name(if nombre.is_empty() { "Datos".to_string() } else { nombre }).map_err(error_xlsx)?;
            for (i, c) in columnas.iter().enumerate() {
                h.write_string_with_format(0, i as u16, c, &negrita).map_err(error_xlsx)?;
            }
            self.fila = 1;
            Ok(())
        }
    }

    impl EscritorFilas for EscritorExcel {
        fn empezar(&mut self, columnas: &[Columna]) -> Result<()> {
            self.columnas = columnas.iter().map(|c| c.nombre.clone()).collect();
            self.hoja_nueva()
        }

        fn escribir(&mut self, filas: &[Fila]) -> Result<()> {
            for f in filas {
                if self.fila > FILAS_HOJA {
                    self.hoja_nueva()?;
                }
                let fila = self.fila;
                let (ff, ffh, fh) = (self.formato_fecha.clone(), self.formato_fecha_hora.clone(), self.formato_hora.clone());
                let opciones = self.opciones.clone();
                let h = self.libro.worksheets_mut().last_mut().ok_or_else(|| Error::Interno("libro sin hojas".into()))?;
                for (c, v) in f.iter().enumerate() {
                    let c = c as u16;
                    let r = match v {
                        Valor::Nulo => continue,
                        Valor::Booleano(b) => h.write_boolean(fila, c, *b),
                        Valor::Entero(n) if n.unsigned_abs() < (1 << 53) => h.write_number(fila, c, *n as f64),
                        Valor::EnteroSinSigno(n) if *n < (1 << 53) => h.write_number(fila, c, *n as f64),
                        Valor::Real(x) if x.is_finite() => h.write_number(fila, c, *x),
                        Valor::Decimal(d) if d.len() <= 15 => match d.parse::<f64>() {
                            Ok(x) => h.write_number(fila, c, x),
                            Err(_) => h.write_string(fila, c, d.clone()),
                        },
                        Valor::Fecha(d) => h.write_number_with_format(fila, c, serie_excel(d.and_time(chrono::NaiveTime::MIN)), &ff),
                        Valor::FechaHora(d) => h.write_number_with_format(fila, c, serie_excel(*d), &ffh),
                        Valor::Hora(t) => {
                            use chrono::Timelike;
                            let s = f64::from(t.num_seconds_from_midnight()) + f64::from(t.nanosecond()) / 1e9;
                            h.write_number_with_format(fila, c, s / 86_400.0, &fh)
                        }
                        otro => {
                            // Excel admite 32 767 caracteres por celda: no se
                            // recorta sin avisar.
                            let t = texto_valor(otro, &opciones);
                            if t.chars().count() > 32_767 {
                                return Err(Error::Formato(format!(
                                    "la columna {} de la fila {} tiene más de 32 767 caracteres, el máximo de una celda de Excel; \
                                     exporte a CSV o JSON para no perder datos",
                                    c + 1,
                                    fila
                                )));
                            }
                            h.write_string(fila, c, t)
                        }
                    };
                    r.map_err(error_xlsx)?;
                }
                self.fila += 1;
            }
            Ok(())
        }

        fn terminar(self: Box<Self>) -> Result<()> {
            let EscritorExcel { mut libro, mut salida, .. } = *self;
            libro.save_to_writer(&mut salida).map_err(error_xlsx)?;
            salida.cerrar()
        }
    }

    /// Lector de una hoja de cálculo (calamine).
    pub(super) fn lector(ruta: &Path, opciones: &OpcionesImportacion) -> Result<Box<dyn LectorFilas>> {
        use calamine::Reader;
        let mut libro = calamine::open_workbook_auto(ruta).map_err(|e| Error::Formato(format!("hoja de cálculo: {e}")))?;
        let nombre = match &opciones.hoja {
            Some(h) => h.clone(),
            None => libro.sheet_names().first().cloned().ok_or_else(|| Error::Formato("el libro no tiene hojas".into()))?,
        };
        let rango = libro.worksheet_range(&nombre).map_err(|e| Error::Formato(format!("hoja «{nombre}»: {e}")))?;
        let mut filas: std::collections::VecDeque<Vec<Valor>> =
            rango.rows().skip(opciones.saltar).map(|f| f.iter().map(valor_celda).collect()).collect();
        let columnas = if opciones.csv.cabecera {
            filas.pop_front().map(|f| f.iter().map(|v| if v.es_nulo() { String::new() } else { v.mostrar() }).collect()).unwrap_or_default()
        } else {
            Vec::new()
        };
        let ancho = filas.iter().map(Vec::len).max().unwrap_or(0).max(columnas.len());
        Ok(Box::new(LectorMemoria { columnas: nombres_columnas(columnas, ancho), filas }))
    }

    fn valor_celda(d: &calamine::Data) -> Valor {
        use calamine::Data;
        match d {
            Data::Empty | Data::Error(_) => Valor::Nulo,
            Data::Int(n) => Valor::Entero(*n),
            Data::Float(x) if x.fract() == 0.0 && x.abs() < 9.0e15 => Valor::Entero(*x as i64),
            Data::Float(x) => Valor::Real(*x),
            Data::String(s) => Valor::Texto(s.clone()),
            Data::Bool(b) => Valor::Booleano(*b),
            Data::DateTime(t) => match desde_serie_excel(t.as_f64()) {
                Some(d) if d.time() == chrono::NaiveTime::MIN => Valor::Fecha(d.date()),
                Some(d) => Valor::FechaHora(d),
                None => Valor::Real(t.as_f64()),
            },
            Data::DateTimeIso(s) | Data::DurationIso(s) => Valor::Texto(s.clone()),
        }
    }
}

#[cfg(not(feature = "excel"))]
mod excel {
    use super::*;

    pub(super) fn escritor(_salida: Box<dyn Salida>, _opciones: &OpcionesExportacion) -> Result<Box<dyn EscritorFilas>> {
        Err(Error::Formato("esta compilación no incluye Excel (característica «excel»)".into()))
    }

    pub(super) fn lector(_ruta: &Path, _opciones: &OpcionesImportacion) -> Result<Box<dyn LectorFilas>> {
        Err(Error::Formato("esta compilación no incluye Excel (característica «excel»)".into()))
    }
}

/// Opciones de importación.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpcionesImportacion {
    pub formato: Formato,
    pub csv: OpcionesCsv,
    /// Hoja de Excel (`None` = la primera).
    pub hoja: Option<String>,
    /// Filas que se saltan al principio.
    pub saltar: usize,
    /// Cómo vienen escritos los binarios en los textos (la misma
    /// codificación que al exportar; `0x…` y `\x…` se leen siempre como
    /// hexadecimal).
    #[serde(default)]
    pub binario: CodificacionBinario,
}

/// Lector de filas de un archivo.
pub trait LectorFilas: Send {
    /// Nombres de las columnas (de la cabecera o `columna_1`…).
    fn columnas(&self) -> &[String];
    /// Siguiente lote de hasta `max` filas (`None` al final). Los valores
    /// son textos, números o nulos tal como vienen; la conversión al tipo
    /// de la columna destino se hace al insertar.
    fn siguiente(&mut self, max: usize) -> Result<Option<Vec<Vec<Valor>>>>;
}

/// Abre un archivo para importarlo.
pub fn lector(ruta: &Path, opciones: &OpcionesImportacion) -> Result<Box<dyn LectorFilas>> {
    match opciones.formato {
        Formato::Csv => lector_csv(ruta, opciones),
        Formato::Json => {
            let f = std::io::BufReader::new(std::fs::File::open(ruta)?);
            let v: serde_json::Value = serde_json::from_reader(f).map_err(|e| Error::Formato(format!("JSON: {e}")))?;
            let objetos: Vec<serde_json::Value> = match v {
                serde_json::Value::Array(a) => a,
                o @ serde_json::Value::Object(_) => vec![o],
                _ => return Err(Error::Formato("el JSON debe ser una lista de objetos".into())),
            };
            Ok(Box::new(lector_json(objetos.into_iter().skip(opciones.saltar))))
        }
        Formato::JsonLineas => {
            use std::io::BufRead;
            let f = std::io::BufReader::new(std::fs::File::open(ruta)?);
            let mut objetos = Vec::new();
            for (n, l) in f.lines().enumerate().skip(opciones.saltar) {
                let l = l?;
                if l.trim().is_empty() {
                    continue;
                }
                objetos.push(serde_json::from_str(&l).map_err(|e| Error::Formato(format!("línea {}: {e}", n + 1)))?);
            }
            Ok(Box::new(lector_json(objetos.into_iter())))
        }
        Formato::Excel => excel::lector(ruta, opciones),
        Formato::SqlInsert => Err(Error::Formato("un archivo .sql no se importa: use «Restaurar» para ejecutarlo".into())),
    }
}

/// Nombres de columnas: los de la cabecera (los vacíos o repetidos se
/// completan) o `columna_1`, `columna_2`…
fn nombres_columnas(cabecera: Vec<String>, ancho: usize) -> Vec<String> {
    let mut r: Vec<String> = Vec::with_capacity(ancho);
    for i in 0..ancho {
        let mut n = cabecera.get(i).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("columna_{}", i + 1));
        if r.contains(&n) {
            n = format!("{n}_{}", i + 1);
        }
        r.push(n);
    }
    r
}

/// Lector sobre filas ya leídas (JSON, Excel).
struct LectorMemoria {
    columnas: Vec<String>,
    filas: std::collections::VecDeque<Vec<Valor>>,
}

impl LectorFilas for LectorMemoria {
    fn columnas(&self) -> &[String] {
        &self.columnas
    }
    fn siguiente(&mut self, max: usize) -> Result<Option<Vec<Vec<Valor>>>> {
        if self.filas.is_empty() {
            return Ok(None);
        }
        let n = max.max(1).min(self.filas.len());
        Ok(Some(self.filas.drain(..n).collect()))
    }
}

fn lector_json(objetos: impl Iterator<Item = serde_json::Value>) -> LectorMemoria {
    let objetos: Vec<serde_json::Value> = objetos.collect();
    let mut columnas: Vec<String> = Vec::new();
    for o in &objetos {
        if let Some(m) = o.as_object() {
            for k in m.keys() {
                if !columnas.contains(k) {
                    columnas.push(k.clone());
                }
            }
        }
    }
    let filas = objetos
        .into_iter()
        .map(|o| columnas.iter().map(|c| o.get(c).cloned().map(crate::valor::desde_json).unwrap_or(Valor::Nulo)).collect())
        .collect();
    LectorMemoria { columnas, filas }
}

/// Decodifica una línea que no es UTF-8 como Windows-1252 (lo habitual
/// en CSV guardados por Excel en español).
fn decodificar(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b
            .iter()
            .map(|&c| match c {
                0x80 => '€',
                0x91 | 0x92 => '\'',
                0x93 | 0x94 => '"',
                0x96 | 0x97 => '-',
                c => char::from(c),
            })
            .collect(),
    }
}

struct LectorCsv {
    columnas: Vec<String>,
    lector: RegistrosCsv<std::io::BufReader<std::fs::File>>,
    nulo: String,
    primera: Option<Vec<Valor>>,
}

/// Campo leído a valor: sin comillas e igual al marcador, NULL; entre
/// comillas, siempre texto (`""` es la cadena vacía).
fn valor_csv(campo: &(Vec<u8>, bool), nulo: &str) -> Valor {
    let t = decodificar(&campo.0);
    if !campo.1 && t == nulo { Valor::Nulo } else { Valor::Texto(t) }
}

fn lector_csv(ruta: &Path, opciones: &OpcionesImportacion) -> Result<Box<dyn LectorFilas>> {
    let c = &opciones.csv;
    let f = std::io::BufReader::new(std::fs::File::open(ruta)?);
    let mut lector = RegistrosCsv::new(f, c.separador, c.comillas);
    for _ in 0..opciones.saltar {
        if lector.siguiente()?.is_none() {
            break;
        }
    }
    let mut leer = || -> Result<Option<Vec<(Vec<u8>, bool)>>> {
        let mut r = lector.siguiente()?;
        if let Some(p) = r.as_mut().and_then(|r| r.first_mut()) {
            // BOM UTF-8 en el primer campo del archivo.
            if let Some(resto) = p.0.strip_prefix(b"\xEF\xBB\xBF") {
                p.0 = resto.to_vec();
            }
        }
        Ok(r)
    };
    let (cabecera, primera) = if c.cabecera {
        (leer()?.unwrap_or_default().iter().map(|x| decodificar(&x.0)).collect::<Vec<_>>(), None)
    } else {
        (Vec::new(), leer()?)
    };
    let ancho = cabecera.len().max(primera.as_ref().map_or(0, Vec::len));
    Ok(Box::new(LectorCsv {
        columnas: nombres_columnas(cabecera, ancho),
        lector,
        nulo: c.nulo.clone(),
        primera: primera.map(|p| p.iter().map(|x| valor_csv(x, &c.nulo)).collect()),
    }))
}

impl LectorFilas for LectorCsv {
    fn columnas(&self) -> &[String] {
        &self.columnas
    }

    fn siguiente(&mut self, max: usize) -> Result<Option<Vec<Vec<Valor>>>> {
        let mut r = Vec::new();
        if let Some(p) = self.primera.take() {
            r.push(p);
        }
        while r.len() < max.max(1) {
            let Some(registro) = self.lector.siguiente()? else { break };
            // Líneas vacías: se ignoran.
            if registro.len() == 1 && registro[0].0.is_empty() && !registro[0].1 {
                continue;
            }
            r.push(registro.iter().map(|x| valor_csv(x, &self.nulo)).collect());
        }
        Ok(if r.is_empty() { None } else { Some(r) })
    }
}

/// Primeras filas y tipos deducidos, para el asistente de importación.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MuestraImportacion {
    pub columnas: Vec<String>,
    pub tipos: Vec<TipoLogico>,
    pub filas: Vec<Vec<Valor>>,
    /// Separador detectado en CSV.
    pub separador: Option<u8>,
}

/// Lee una muestra y deduce separador y tipos.
pub fn muestra(ruta: &Path, opciones: &OpcionesImportacion, filas: usize) -> Result<MuestraImportacion> {
    let mut opciones = opciones.clone();
    let mut separador = None;
    if opciones.formato == Formato::Csv {
        let s = detectar_separador(ruta)?;
        if let Some(x) = s {
            opciones.csv.separador = x;
        }
        separador = Some(opciones.csv.separador);
    }
    let mut l = lector(ruta, &opciones)?;
    let leidas = l.siguiente(filas.max(1))?.unwrap_or_default();
    let columnas = l.columnas().to_vec();
    let tipos = (0..columnas.len()).map(|i| deducir_tipo(leidas.iter().filter_map(|f| f.get(i)))).collect();
    Ok(MuestraImportacion { columnas, tipos, filas: leidas, separador })
}

/// Separador más probable de un CSV: el que aparece el mismo número de
/// veces (y más de cero) en las primeras líneas.
fn detectar_separador(ruta: &Path) -> Result<Option<u8>> {
    use std::io::BufRead;
    let f = std::io::BufReader::new(std::fs::File::open(ruta)?);
    let lineas: Vec<String> = f.split(b'\n').take(20).filter_map(|l| l.ok()).map(|l| decodificar(&l)).filter(|l| !l.trim().is_empty()).collect();
    let mut mejor: Option<(u8, usize, usize)> = None;
    for c in [b',', b';', b'\t', b'|'] {
        // Cuenta fuera de comillas.
        let cuentas: Vec<usize> = lineas
            .iter()
            .map(|l| {
                let mut dentro = false;
                l.bytes().filter(|&b| {
                    if b == b'"' {
                        dentro = !dentro;
                    }
                    !dentro && b == c
                }).count()
            })
            .collect();
        let Some(&primera) = cuentas.first() else { continue };
        let iguales = cuentas.iter().filter(|&&n| n == primera).count();
        if primera > 0 && mejor.is_none_or(|(_, i, p)| iguales > i || (iguales == i && primera > p)) {
            mejor = Some((c, iguales, primera));
        }
    }
    Ok(mejor.map(|(c, _, _)| c))
}

/// Tipo lógico que encaja con todos los valores no nulos de una muestra.
fn deducir_tipo<'a>(valores: impl Iterator<Item = &'a Valor>) -> TipoLogico {
    let candidatos = [
        TipoLogico::Entero,
        TipoLogico::Decimal,
        TipoLogico::Booleano,
        TipoLogico::Fecha,
        TipoLogico::FechaHora,
        TipoLogico::Uuid,
    ];
    let valores: Vec<&Valor> = valores.filter(|v| !v.es_nulo() && !matches!(v, Valor::Texto(t) if t.is_empty())).collect();
    if valores.is_empty() {
        return TipoLogico::Texto;
    }
    let encaja = |v: &Valor, t: TipoLogico| match v {
        Valor::Texto(s) => {
            let ok = Valor::desde_texto(s, t).is_ok();
            // «1» y «0» son enteros antes que lógicos; «2026» no es una fecha.
            ok && !(t == TipoLogico::Booleano && s.trim().chars().all(|c| c.is_ascii_digit()))
        }
        otro => otro.tipo() == t || (t == TipoLogico::Decimal && matches!(otro.tipo(), TipoLogico::Entero | TipoLogico::Real)),
    };
    candidatos.into_iter().find(|t| valores.iter().all(|v| encaja(v, *t))).unwrap_or(TipoLogico::Texto)
}

/// Qué hacer con una fila que falla.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AlFallarFila {
    /// Deshacer todo y parar.
    #[default]
    Detener,
    /// Saltarla y anotarla en el informe.
    Saltar,
}

/// Plan de importación hecho en el asistente.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanImportacion {
    pub archivo: PathBuf,
    pub opciones: OpcionesImportacion,
    pub destino: RefTabla,
    /// Para cada columna destino, la columna del archivo (índice) o
    /// `None` para dejar su valor por defecto.
    pub correspondencias: Vec<(String, Option<usize>)>,
    /// Crear la tabla antes (con el DDL del diseñador).
    pub crear: Option<dbcontroler_sql::ddl::DefinicionTabla>,
    /// Vaciar la tabla antes (pide confirmación en la interfaz).
    pub vaciar: bool,
    pub filas_por_lote: usize,
    pub al_fallar: AlFallarFila,
}

/// Informe de una importación.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InformeImportacion {
    pub leidas: u64,
    pub insertadas: u64,
    /// (número de fila del archivo, motivo)
    pub saltadas: Vec<(u64, String)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn columnas() -> Arc<[Columna]> {
        vec![
            Columna::simple("id", "int", TipoLogico::Entero),
            Columna::simple("título", "text", TipoLogico::Texto),
            Columna::simple("precio", "numeric", TipoLogico::Decimal),
            Columna::simple("portada", "blob", TipoLogico::Binario),
            Columna::simple("publicado", "date", TipoLogico::Fecha),
        ]
        .into()
    }

    fn filas() -> Vec<Fila> {
        let d = chrono::NaiveDate::from_ymd_opt(1605, 1, 16).unwrap();
        vec![
            vec![Valor::Entero(1), Valor::Texto("El Quijote, \"primera\"".into()), Valor::Decimal("19.95".into()), Valor::Binario(vec![1, 2]), Valor::Fecha(d)].into(),
            vec![Valor::Entero(2), Valor::Nulo, Valor::Decimal("123456789012345678901234567890.5".into()), Valor::Nulo, Valor::Nulo].into(),
        ]
    }

    fn exportar(formato: Formato, ruta: &Path) {
        let mut o = OpcionesExportacion::new(formato, Dialecto::Postgres);
        o.tabla_insert = Some(RefTabla::new(Some("public"), "libros"));
        let mut w = escritor_archivo(ruta, &o).unwrap();
        w.empezar(&columnas()).unwrap();
        w.escribir(&filas()).unwrap();
        w.terminar().unwrap();
    }

    #[test]
    fn serie_de_excel_con_microsegundos() {
        let d = chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap().and_hms_micro_opt(10, 20, 30, 123_456).unwrap();
        assert_eq!(desde_serie_excel(serie_excel(d)), Some(d));
    }

    #[test]
    fn csv_ida_y_vuelta() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("libros.csv");
        exportar(Formato::Csv, &r);
        let t = std::fs::read_to_string(&r).unwrap();
        assert!(t.starts_with("id,título,precio,portada,publicado\n1,\"El Quijote, \"\"primera\"\"\",19.95,AQI=,1605-01-16\n"), "{t}");
        let o = OpcionesImportacion { formato: Formato::Csv, csv: OpcionesCsv::default(), hoja: None, saltar: 0, binario: Default::default() };
        let m = muestra(&r, &o, 10).unwrap();
        assert_eq!(m.separador, Some(b','));
        assert_eq!(m.columnas[1], "título");
        assert_eq!(m.tipos[0], TipoLogico::Entero);
        assert_eq!(m.tipos[2], TipoLogico::Decimal);
        assert_eq!(m.tipos[4], TipoLogico::Fecha);
        assert_eq!(m.filas[1][1], Valor::Nulo);
        assert_eq!(m.filas[0][1], Valor::Texto("El Quijote, \"primera\"".into()));
        // Sin archivos temporales olvidados.
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }

    #[test]
    fn csv_con_punto_y_coma_y_latin1() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("socios.csv");
        std::fs::write(&r, b"nombre;ciudad\nAna;C\xe1diz\nLuis;Le\xf3n\n").unwrap();
        let o = OpcionesImportacion { formato: Formato::Csv, csv: OpcionesCsv::default(), hoja: None, saltar: 0, binario: Default::default() };
        let m = muestra(&r, &o, 10).unwrap();
        assert_eq!(m.separador, Some(b';'));
        assert_eq!(m.filas[0][1], Valor::Texto("Cádiz".into()));
        assert_eq!(m.filas[1][1], Valor::Texto("León".into()));
    }

    #[test]
    fn json_y_lineas() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("libros.json");
        exportar(Formato::Json, &r);
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&r).unwrap()).unwrap();
        assert_eq!(v[0]["id"], 1);
        assert_eq!(v[1]["precio"], "123456789012345678901234567890.5");
        assert!(v[1]["título"].is_null());
        let o = OpcionesImportacion { formato: Formato::Json, csv: OpcionesCsv::default(), hoja: None, saltar: 0, binario: Default::default() };
        let mut l = lector(&r, &o).unwrap();
        // Las claves se leen en el orden del archivo.
        assert_eq!(l.columnas(), ["id", "título", "precio", "portada", "publicado"]);
        assert_eq!(l.siguiente(10).unwrap().unwrap().len(), 2);
        let r = d.path().join("libros.jsonl");
        exportar(Formato::JsonLineas, &r);
        assert_eq!(std::fs::read_to_string(&r).unwrap().lines().count(), 2);
        let o = OpcionesImportacion { formato: Formato::JsonLineas, ..o };
        let mut l = lector(&r, &o).unwrap();
        assert_eq!(l.siguiente(1).unwrap().unwrap().len(), 1);
        assert_eq!(l.siguiente(5).unwrap().unwrap().len(), 1);
        assert!(l.siguiente(5).unwrap().is_none());
    }

    #[test]
    fn inserts() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("libros.sql");
        exportar(Formato::SqlInsert, &r);
        let t = std::fs::read_to_string(&r).unwrap();
        assert!(t.starts_with("INSERT INTO public.libros (\"id\", \"título\", \"precio\", \"portada\", \"publicado\") VALUES\n  (1, 'El Quijote, \"primera\"', 19.95, '\\x0102'::bytea, '1605-01-16'),\n  (2, NULL,"), "{t}");
    }

    #[cfg(feature = "excel")]
    #[test]
    fn excel_ida_y_vuelta() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("libros.xlsx");
        exportar(Formato::Excel, &r);
        let o = OpcionesImportacion { formato: Formato::Excel, csv: OpcionesCsv::default(), hoja: None, saltar: 0, binario: Default::default() };
        let m = muestra(&r, &o, 10).unwrap();
        assert_eq!(m.columnas, ["id", "título", "precio", "portada", "publicado"]);
        assert_eq!(m.filas[0][0], Valor::Entero(1));
        assert_eq!(m.filas[0][2], Valor::Real(19.95));
        assert_eq!(m.filas[0][4], Valor::Fecha(chrono::NaiveDate::from_ymd_opt(1605, 1, 16).unwrap()));
        assert_eq!(m.tipos[4], TipoLogico::Fecha);
    }

    #[test]
    fn cancelar_no_deja_archivo() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("a.csv");
        {
            let o = OpcionesExportacion::new(Formato::Csv, Dialecto::Sqlite);
            let mut w = escritor_archivo(&r, &o).unwrap();
            w.empezar(&columnas()).unwrap();
            w.escribir(&filas()).unwrap();
        }
        assert!(!r.exists());
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
    }
}
