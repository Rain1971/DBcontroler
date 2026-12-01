//! Historial de consultas y scripts guardados.
//!
//! * Historial: `datos/historial.jsonl`, una línea JSON por ejecución del
//!   editor (no las internas). Se recorta a `maximo` entradas al abrir.
//!   No guarda resultados ni parámetros, solo el SQL.
//! * Scripts: archivos `.sql` en `datos/scripts/<carpeta>/`. La carpeta
//!   puede ser la de un perfil (por `id`) o `comunes`. Un comentario de
//!   cabecera `-- dbcontroler: conexion=<uuid>` recuerda la conexión.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use dbcontroler_sql::validacion::ClaseSentencia;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Error, Result};

/// Principio de la línea que recuerda la conexión de un script.
const CABECERA: &str = "-- dbcontroler: conexion=";
/// Segunda línea de cabecera: la base en la que se trabajaba.
const CABECERA_BASE: &str = "-- dbcontroler: base=";

/// Entrada del historial.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntradaHistorial {
    pub fecha: DateTime<Local>,
    pub conexion: Uuid,
    /// Nombre del perfil en ese momento (por si se borra).
    pub nombre_conexion: String,
    pub base: Option<String>,
    pub sql: String,
    pub clase: ClaseSentencia,
    pub duracion_ms: u64,
    pub filas: Option<u64>,
    pub error: Option<String>,
    /// Marcada como favorita (no se recorta).
    #[serde(default)]
    pub favorita: bool,
}

/// Filtro del panel de historial.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FiltroHistorial {
    pub conexion: Option<Uuid>,
    /// Texto que debe aparecer en el SQL (sin distinguir mayúsculas).
    pub texto: Option<String>,
    pub solo_errores: bool,
    pub solo_favoritas: bool,
    pub desde: Option<DateTime<Local>>,
    pub maximo: usize,
}

/// Historial en disco.
#[derive(Debug)]
pub struct Historial {
    ruta: PathBuf,
    maximo: usize,
}

impl Historial {
    /// Abre (y recorta si hace falta) el historial.
    pub fn abrir(ruta: &Path, maximo: usize) -> Result<Historial> {
        let h = Historial { ruta: ruta.to_path_buf(), maximo };
        if let Some(c) = ruta.parent() {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(c)?;
        }
        let entradas = h.leer_todas()?;
        if maximo > 0 && entradas.len() > maximo {
            // Se conservan las favoritas y las más recientes.
            let favoritas = entradas.iter().filter(|e| e.favorita).count();
            let mut sobran = entradas.len() - maximo.max(favoritas);
            let mut quedan = Vec::with_capacity(maximo);
            for e in entradas {
                if sobran > 0 && !e.favorita {
                    sobran -= 1;
                    continue;
                }
                quedan.push(e);
            }
            h.escribir_todas(&quedan)?;
        }
        Ok(h)
    }

    fn leer_todas(&self) -> Result<Vec<EntradaHistorial>> {
        let texto = match std::fs::read_to_string(&self.ruta) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        // Las líneas dañadas (un corte de luz a mitad de escritura) se ignoran.
        Ok(texto.lines().filter(|l| !l.trim().is_empty()).filter_map(|l| serde_json::from_str(l).ok()).collect())
    }

    fn escribir_todas(&self, entradas: &[EntradaHistorial]) -> Result<()> {
        let mut t = String::new();
        for e in entradas {
            t.push_str(&serde_json::to_string(e).map_err(|e| Error::Interno(e.to_string()))?);
            t.push('\n');
        }
        crate::rutas::escribir_atomico(&self.ruta, t.as_bytes())
    }

    /// Añade una entrada al final del archivo.
    pub fn anotar(&self, entrada: &EntradaHistorial) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut linea = serde_json::to_string(entrada).map_err(|e| Error::Interno(e.to_string()))?;
        linea.push('\n');
        let mut f = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(&self.ruta)?;
        f.write_all(linea.as_bytes())?;
        Ok(())
    }

    /// Entradas más recientes primero.
    pub fn buscar(&self, filtro: &FiltroHistorial) -> Result<Vec<EntradaHistorial>> {
        let texto = filtro.texto.as_deref().map(crate::resultado::normalizar).filter(|t| !t.is_empty());
        let mut r: Vec<EntradaHistorial> = self
            .leer_todas()?
            .into_iter()
            .rev()
            .filter(|e| filtro.conexion.is_none_or(|c| c == e.conexion))
            .filter(|e| !filtro.solo_errores || e.error.is_some())
            .filter(|e| !filtro.solo_favoritas || e.favorita)
            .filter(|e| filtro.desde.is_none_or(|d| e.fecha >= d))
            .filter(|e| texto.as_ref().is_none_or(|t| crate::resultado::normalizar(&e.sql).contains(t.as_str())))
            .collect();
        if filtro.maximo > 0 {
            r.truncate(filtro.maximo);
        }
        Ok(r)
    }

    /// Cambia la marca de favorita (reescritura atómica).
    pub fn marcar_favorita(&self, fecha: DateTime<Local>, favorita: bool) -> Result<()> {
        let mut todas = self.leer_todas()?;
        let mut encontrada = false;
        for e in todas.iter_mut().filter(|e| e.fecha == fecha) {
            e.favorita = favorita;
            encontrada = true;
        }
        if !encontrada {
            return Err(Error::Configuracion("esa entrada ya no está en el historial".into()));
        }
        self.escribir_todas(&todas)
    }

    /// Borra todo (o lo de una conexión). Las favoritas también.
    pub fn vaciar(&self, conexion: Option<Uuid>) -> Result<()> {
        let quedan: Vec<EntradaHistorial> = match conexion {
            None => Vec::new(),
            Some(c) => self.leer_todas()?.into_iter().filter(|e| e.conexion != c).collect(),
        };
        self.escribir_todas(&quedan)
    }

    pub fn ruta(&self) -> &Path {
        &self.ruta
    }

    pub fn maximo(&self) -> usize {
        self.maximo
    }
}

/// Script guardado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptGuardado {
    pub ruta: PathBuf,
    pub nombre: String,
    pub conexion: Option<Uuid>,
    /// Base en la que se guardó (para abrirlo en ella).
    #[serde(default)]
    pub base: Option<String>,
    pub modificado: DateTime<Local>,
    pub bytes: u64,
}

/// Carpeta de scripts.
#[derive(Debug, Clone)]
pub struct Scripts {
    carpeta: PathBuf,
}

impl Scripts {
    pub fn en(carpeta: &Path) -> Scripts {
        Scripts { carpeta: carpeta.to_path_buf() }
    }

    /// Scripts de una conexión (`None` = todos), por nombre.
    pub fn listar(&self, conexion: Option<Uuid>) -> Result<Vec<ScriptGuardado>> {
        let carpetas: Vec<PathBuf> = match conexion {
            Some(c) => vec![self.carpeta.join(c.to_string())],
            None => match std::fs::read_dir(&self.carpeta) {
                Ok(d) => d.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
                Err(e) => return Err(e.into()),
            },
        };
        let mut r = Vec::new();
        for c in carpetas {
            let Ok(d) = std::fs::read_dir(&c) else { continue };
            for e in d.flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) == Some("sql") && p.is_file() {
                    r.push(Self::datos(&p)?);
                }
            }
        }
        r.sort_by(|a, b| crate::valor::comparar_natural(&a.nombre, &b.nombre));
        Ok(r)
    }

    fn datos(ruta: &Path) -> Result<ScriptGuardado> {
        let m = std::fs::metadata(ruta)?;
        let conexion = ruta.parent().and_then(|c| c.file_name()).and_then(|n| n.to_str()).and_then(|n| Uuid::parse_str(n).ok());
        let modificado = m.modified().map(DateTime::<Local>::from).unwrap_or_else(|_| Local::now());
        // La base va en la segunda línea de la cabecera (solo se leen las
        // primeras líneas).
        let base = {
            use std::io::BufRead;
            std::fs::File::open(ruta)
                .ok()
                .map(|f| std::io::BufReader::new(f).lines().take(2).map_while(std::result::Result::ok).collect::<Vec<_>>())
                .unwrap_or_default()
                .iter()
                .find_map(|l| l.strip_prefix(CABECERA_BASE).map(str::to_string))
        };
        Ok(ScriptGuardado {
            ruta: ruta.to_path_buf(),
            nombre: ruta.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            conexion,
            base,
            modificado,
            bytes: m.len(),
        })
    }

    /// Texto del script (sin las líneas de cabecera de la conexión y la base).
    pub fn leer(&self, ruta: &Path) -> Result<String> {
        let t = std::fs::read_to_string(ruta)?;
        let t = match t.strip_prefix(CABECERA) {
            Some(resto) => resto.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or_default(),
            None => t,
        };
        Ok(match t.strip_prefix(CABECERA_BASE) {
            Some(resto) => resto.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or_default(),
            None => t,
        })
    }

    /// Guarda (atómico). Rechaza nombres con `/` o que empiecen por `.`.
    pub fn guardar(&self, nombre: &str, conexion: Option<Uuid>, texto: &str) -> Result<ScriptGuardado> {
        self.guardar_en(nombre, conexion, None, texto)
    }

    /// Como [`Scripts::guardar`], recordando la base en la que se trabaja.
    pub fn guardar_en(&self, nombre: &str, conexion: Option<Uuid>, base: Option<&str>, texto: &str) -> Result<ScriptGuardado> {
        let archivo = nombre_valido(nombre)?;
        let carpeta = self.carpeta.join(conexion.map_or_else(|| "comunes".to_string(), |c| c.to_string()));
        let ruta = carpeta.join(archivo);
        let mut contenido = String::new();
        if let Some(c) = conexion {
            contenido.push_str(&format!("{CABECERA}{c}\n"));
            if let Some(b) = base.filter(|b| !b.is_empty() && !b.contains('\n')) {
                contenido.push_str(&format!("{CABECERA_BASE}{b}\n"));
            }
        }
        contenido.push_str(texto);
        crate::rutas::escribir_atomico(&ruta, contenido.as_bytes())?;
        Self::datos(&ruta)
    }

    pub fn renombrar(&self, ruta: &Path, nuevo: &str) -> Result<ScriptGuardado> {
        let archivo = nombre_valido(nuevo)?;
        let destino = ruta.parent().ok_or_else(|| Error::Configuracion("ruta sin carpeta".into()))?.join(archivo);
        if destino.exists() {
            return Err(Error::Configuracion(format!("ya hay un script llamado «{nuevo}»")));
        }
        std::fs::rename(ruta, &destino)?;
        Self::datos(&destino)
    }

    /// Lo manda a la papelera de freedesktop (`$XDG_DATA_HOME/Trash`, con
    /// su `.trashinfo`); nunca borra en firme.
    pub fn a_la_papelera(&self, ruta: &Path) -> Result<()> {
        let datos = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .ok_or_else(|| Error::Configuracion("no se conoce la carpeta personal (HOME)".into()))?;
        a_la_papelera_en(ruta, &datos.join("Trash"))
    }

    pub fn carpeta(&self) -> &Path {
        &self.carpeta
    }
}

/// Comprueba un nombre de script y le añade `.sql`.
fn nombre_valido(nombre: &str) -> Result<String> {
    let n = nombre.trim();
    if n.is_empty() || n.contains('/') || n.contains('\0') || n.starts_with('.') {
        return Err(Error::Configuracion(format!("«{nombre}» no vale como nombre de script")));
    }
    Ok(if n.to_ascii_lowercase().ends_with(".sql") { n.to_string() } else { format!("{n}.sql") })
}

/// Mueve un archivo a una papelera de freedesktop concreta.
pub(crate) fn a_la_papelera_en(ruta: &Path, papelera: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let ruta = std::fs::canonicalize(ruta)?;
    let archivos = papelera.join("files");
    let info = papelera.join("info");
    for c in [&archivos, &info] {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(c)?;
    }
    let base = ruta.file_name().and_then(|n| n.to_str()).unwrap_or("script.sql").to_string();
    let mut nombre = base.clone();
    let mut n = 1;
    while archivos.join(&nombre).exists() || info.join(format!("{nombre}.trashinfo")).exists() {
        n += 1;
        nombre = match base.rsplit_once('.') {
            Some((a, b)) => format!("{a}.{n}.{b}"),
            None => format!("{base}.{n}"),
        };
    }
    let fecha = Local::now().format("%Y-%m-%dT%H:%M:%S");
    let ruta_codificada = codificar_ruta(&ruta.to_string_lossy());
    let texto = format!("[Trash Info]\nPath={ruta_codificada}\nDeletionDate={fecha}\n");
    crate::rutas::escribir_atomico(&info.join(format!("{nombre}.trashinfo")), texto.as_bytes())?;
    let destino = archivos.join(&nombre);
    if std::fs::rename(&ruta, &destino).is_err() {
        // Otro sistema de archivos: copiar y quitar.
        std::fs::copy(&ruta, &destino)?;
        std::fs::remove_file(&ruta)?;
    }
    Ok(())
}

/// Codificación por porcentaje de una ruta (RFC 2396, como pide la
/// especificación de la papelera).
fn codificar_ruta(ruta: &str) -> String {
    let mut r = String::new();
    for b in ruta.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            r.push(b as char);
        } else {
            r.push_str(&format!("%{b:02X}"));
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entrada(sql: &str, conexion: Uuid, segundos: i64) -> EntradaHistorial {
        EntradaHistorial {
            fecha: Local::now() + chrono::Duration::seconds(segundos),
            conexion,
            nombre_conexion: "Biblioteca".into(),
            base: None,
            sql: sql.into(),
            clase: ClaseSentencia::Lectura,
            duracion_ms: 3,
            filas: Some(1),
            error: None,
            favorita: false,
        }
    }

    #[test]
    fn historial_completo() {
        let d = tempfile::tempdir().unwrap();
        let ruta = d.path().join("datos/historial.jsonl");
        let h = Historial::abrir(&ruta, 3).unwrap();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let primera = entrada("SELECT * FROM libros", a, 0);
        h.anotar(&primera).unwrap();
        h.marcar_favorita(primera.fecha, true).unwrap();
        for i in 1..5 {
            let mut e = entrada(&format!("SELECT {i} FROM autores"), if i % 2 == 0 { a } else { b }, i);
            e.error = (i == 3).then(|| "no existe".to_string());
            h.anotar(&e).unwrap();
        }
        // Línea dañada: se ignora.
        std::fs::OpenOptions::new().append(true).open(&ruta).unwrap().write_all(b"{roto\n").unwrap();
        let todo = h.buscar(&FiltroHistorial::default()).unwrap();
        assert_eq!(todo.len(), 5);
        assert_eq!(todo[0].sql, "SELECT 4 FROM autores");
        let f = FiltroHistorial { texto: Some("LIBROS".into()), ..Default::default() };
        assert_eq!(h.buscar(&f).unwrap().len(), 1);
        let f = FiltroHistorial { solo_errores: true, ..Default::default() };
        assert_eq!(h.buscar(&f).unwrap()[0].sql, "SELECT 3 FROM autores");
        let f = FiltroHistorial { conexion: Some(b), maximo: 1, ..Default::default() };
        assert_eq!(h.buscar(&f).unwrap().len(), 1);
        // Al reabrir se recorta a 3 conservando la favorita.
        let h = Historial::abrir(&ruta, 3).unwrap();
        let todo = h.buscar(&FiltroHistorial::default()).unwrap();
        assert_eq!(todo.len(), 3);
        assert!(todo.iter().any(|e| e.favorita));
        h.vaciar(Some(a)).unwrap();
        assert!(h.buscar(&FiltroHistorial::default()).unwrap().iter().all(|e| e.conexion == b));
        h.vaciar(None).unwrap();
        assert!(h.buscar(&FiltroHistorial::default()).unwrap().is_empty());
    }

    use std::io::Write;

    #[test]
    fn scripts_y_papelera() {
        let d = tempfile::tempdir().unwrap();
        let s = Scripts::en(&d.path().join("scripts"));
        let c = Uuid::new_v4();
        assert!(s.guardar("../fuera", None, "x").is_err());
        assert!(s.guardar(".oculto", None, "x").is_err());
        let a = s.guardar("informe mensual", Some(c), "SELECT 1;\n").unwrap();
        assert_eq!(a.conexion, Some(c));
        assert_eq!(s.leer(&a.ruta).unwrap(), "SELECT 1;\n");
        assert!(std::fs::read_to_string(&a.ruta).unwrap().starts_with("-- dbcontroler: conexion="));
        assert_eq!(a.base, None);
        // Con la base: se recuerda y no forma parte del texto.
        let b = s.guardar_en("purga cola", Some(c), Some("CONTABILIDAD"), "DELETE FROM dbo.Cola WHERE id < 100;\n").unwrap();
        assert_eq!(b.base.as_deref(), Some("CONTABILIDAD"));
        assert_eq!(s.leer(&b.ruta).unwrap(), "DELETE FROM dbo.Cola WHERE id < 100;\n");
        a_la_papelera_en(&b.ruta, &d.path().join("Trash0")).unwrap();
        s.guardar("comun 10", None, "SELECT 2").unwrap();
        s.guardar("comun 9", None, "SELECT 3").unwrap();
        let todos = s.listar(None).unwrap();
        assert_eq!(todos.len(), 3);
        assert_eq!(s.listar(Some(c)).unwrap().len(), 1);
        let comunes: Vec<String> = todos.iter().filter(|x| x.conexion.is_none()).map(|x| x.nombre.clone()).collect();
        assert_eq!(comunes, vec!["comun 9", "comun 10"]);
        let r = s.renombrar(&a.ruta, "informe anual").unwrap();
        assert_eq!(r.nombre, "informe anual");
        let papelera = d.path().join("Trash");
        a_la_papelera_en(&r.ruta, &papelera).unwrap();
        assert!(!r.ruta.exists());
        assert!(papelera.join("files/informe anual.sql").exists());
        let info = std::fs::read_to_string(papelera.join("info/informe anual.sql.trashinfo")).unwrap();
        assert!(info.contains("informe%20anual.sql"), "{info}");
    }
}
