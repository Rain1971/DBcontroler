//! Carpetas de DBcontroler (XDG).
//!
//! | Ruta | Contenido |
//! |---|---|
//! | `config/conexiones.toml` | perfiles de conexión (sin contraseñas) |
//! | `config/interfaz.toml` | preferencias de la interfaz |
//! | `config/estilo.css` | hoja de estilo propia, opcional |
//! | `config/plantillas.toml` | plantillas del usuario |
//! | `config/hosts_conocidos` | huellas SSH aceptadas |
//! | `datos/historial.jsonl` | historial de consultas |
//! | `datos/scripts/` | scripts guardados |
//! | `datos/editor/` | pestañas abiertas del editor (autoguardado) |
//! | `cache/catalogos/` | catálogos para arrancar sin esperar |

use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// Nombre de la carpeta de la aplicación dentro de las XDG.
pub const CARPETA: &str = "dbcontroler";

/// Carpetas de la aplicación.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rutas {
    pub config: PathBuf,
    pub datos: PathBuf,
    pub cache: PathBuf,
}

impl Rutas {
    /// A partir de `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME` y
    /// `HOME`. Los valores vacíos o relativos se ignoran, como pide la
    /// especificación XDG.
    pub fn desde_entorno() -> Result<Rutas> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| Error::Configuracion("no se conoce la carpeta personal (HOME)".into()))?;
        let xdg = |var: &str, defecto: &str| {
            std::env::var_os(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(defecto))
                .join(CARPETA)
        };
        Ok(Rutas {
            config: xdg("XDG_CONFIG_HOME", ".config"),
            datos: xdg("XDG_DATA_HOME", ".local/share"),
            cache: xdg("XDG_CACHE_HOME", ".cache"),
        })
    }

    /// Todo bajo una carpeta (pruebas y modo aislado).
    pub fn en(base: &Path) -> Rutas {
        Rutas { config: base.join("config"), datos: base.join("datos"), cache: base.join("cache") }
    }

    pub fn conexiones(&self) -> PathBuf {
        self.config.join("conexiones.toml")
    }
    pub fn interfaz(&self) -> PathBuf {
        self.config.join("interfaz.toml")
    }
    pub fn estilo(&self) -> PathBuf {
        self.config.join("estilo.css")
    }
    pub fn plantillas(&self) -> PathBuf {
        self.config.join("plantillas.toml")
    }
    pub fn hosts_conocidos(&self) -> PathBuf {
        self.config.join("hosts_conocidos")
    }
    pub fn historial(&self) -> PathBuf {
        self.datos.join("historial.jsonl")
    }
    pub fn scripts(&self) -> PathBuf {
        self.datos.join("scripts")
    }
    pub fn editor(&self) -> PathBuf {
        self.datos.join("editor")
    }
    pub fn catalogos(&self) -> PathBuf {
        self.cache.join("catalogos")
    }
}

/// Escribe un archivo de forma atómica (temporal en la misma carpeta +
/// `rename`) con permisos 600; crea la carpeta con 700 si no existe.
pub fn escribir_atomico(ruta: &Path, contenido: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let carpeta = ruta.parent().ok_or_else(|| Error::Configuracion(format!("ruta sin carpeta: {}", ruta.display())))?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(carpeta)?;
    let nombre = ruta.file_name().and_then(|n| n.to_str()).unwrap_or("archivo");
    let temporal = carpeta.join(format!(".{nombre}.{}.tmp", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temporal)?;
        f.write_all(contenido)?;
        f.sync_all()?;
    }
    std::fs::rename(&temporal, ruta)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rutas_bajo_una_carpeta() {
        let r = Rutas::en(Path::new("/tmp/x"));
        assert_eq!(r.conexiones(), Path::new("/tmp/x/config/conexiones.toml"));
        assert_eq!(r.historial(), Path::new("/tmp/x/datos/historial.jsonl"));
    }

    #[test]
    fn escritura_atomica_con_permisos() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let ruta = d.path().join("sub/archivo.toml");
        escribir_atomico(&ruta, b"hola").unwrap();
        assert_eq!(std::fs::read(&ruta).unwrap(), b"hola");
        assert_eq!(std::fs::metadata(&ruta).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
