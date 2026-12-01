//! Preferencias de la interfaz, en `$XDG_CONFIG_HOME/dbcontroler/interfaz.toml`.
//!
//! ```toml
//! tema = "sistema"          # sistema | oscuro | claro
//! opacidad = 0.55           # cristal, de 0,25 a 1 (sin valor: según el escritorio)
//! fuente_editor = "JetBrains Mono 12"
//! limite_filas = 1000       # filas que pide el editor (0 = todas)
//! autocompletado_auto = true
//!
//! [atajos]
//! ejecutar = "<Control>Return"
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Tema elegido por el usuario.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tema {
    /// El del escritorio (portal de configuración o GTK).
    #[default]
    Sistema,
    /// Cristal oscuro (paleta Catppuccin Mocha).
    Oscuro,
    /// Cristal claro (paleta Catppuccin Latte).
    Claro,
}

impl Tema {
    pub const TODOS: [Tema; 3] = [Tema::Sistema, Tema::Oscuro, Tema::Claro];

    pub fn nombre(self) -> &'static str {
        match self {
            Tema::Sistema => "Como el sistema",
            Tema::Oscuro => "Oscuro",
            Tema::Claro => "Claro",
        }
    }
}

/// Tema efectivo (ya resuelto el de «Sistema»).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemaEfectivo {
    Oscuro,
    Claro,
}

impl TemaEfectivo {
    pub fn clase(self) -> &'static str {
        match self {
            TemaEfectivo::Oscuro => "oscuro",
            TemaEfectivo::Claro => "claro",
        }
    }
}

pub const OPACIDAD_MIN: f64 = 0.25;
pub const OPACIDAD_MAX: f64 = 1.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferencias {
    pub tema: Tema,
    /// `None`: 0,55 en escritorios que desenfocan (Hyprland, KDE, SwayFX)
    /// y 0,92 en el resto (GNOME).
    pub opacidad: Option<f64>,
    /// Descripción de Pango («JetBrains Mono 12»); vacía = la de serie.
    pub fuente_editor: String,
    /// Filas que pide el editor antes de esperar (0 = todas).
    pub limite_filas: u64,
    /// Filas por lote del motor.
    pub tamano_lote: usize,
    /// Memoria máxima de un resultado (MiB): al superarla se deja de pedir.
    pub memoria_max_mib: u64,
    pub autocompletado_auto: bool,
    pub alias_automaticos: bool,
    pub palabras_mayusculas: bool,
    /// Sangría del formateador (0 = tabulador).
    pub sangria: u8,
    pub comas_delante: bool,
    /// Comprobaciones de la validación desactivadas (nombre del código).
    pub validaciones_desactivadas: Vec<String>,
    /// Explicar automáticamente los errores en el panel de ayuda.
    pub ayuda_errores: bool,
    pub navegador_visible: bool,
    /// Anchura del navegador lateral (píxeles; se cambia arrastrando el
    /// borde entre el navegador y el área de trabajo).
    pub ancho_navegador: i32,
    pub panel_inferior_visible: bool,
    /// Atajos cambiados por el usuario (acción → acelerador de GTK).
    pub atajos: BTreeMap<String, String>,
    /// Conexiones abiertas recientemente (uuid), la más reciente primero.
    pub recientes: Vec<String>,
}

impl Default for Preferencias {
    fn default() -> Self {
        Preferencias {
            tema: Tema::Sistema,
            opacidad: None,
            fuente_editor: String::new(),
            limite_filas: 1000,
            tamano_lote: 500,
            memoria_max_mib: 1024,
            autocompletado_auto: true,
            alias_automaticos: true,
            palabras_mayusculas: true,
            sangria: 2,
            comas_delante: false,
            validaciones_desactivadas: Vec::new(),
            ayuda_errores: true,
            navegador_visible: true,
            ancho_navegador: ANCHO_NAVEGADOR,
            panel_inferior_visible: true,
            atajos: BTreeMap::new(),
            recientes: Vec::new(),
        }
    }
}

/// Anchura del navegador lateral de serie, mínima y máxima.
pub const ANCHO_NAVEGADOR: i32 = 280;
pub const ANCHO_NAVEGADOR_MIN: i32 = 200;
pub const ANCHO_NAVEGADOR_MAX: i32 = 900;

/// ¿El escritorio desenfoca lo que hay detrás de las ventanas translúcidas?
pub fn escritorio_con_desenfoque() -> bool {
    let escritorio = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_ascii_lowercase();
    let sesion = std::env::var("XDG_SESSION_DESKTOP").unwrap_or_default().to_ascii_lowercase();
    ["hyprland", "kde", "swayfx", "wayfire"].iter().any(|e| escritorio.contains(e) || sesion.contains(e))
        || std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
}

impl Preferencias {
    /// Archivo de las preferencias.
    pub fn ruta(carpeta_config: &Path) -> PathBuf {
        carpeta_config.join("interfaz.toml")
    }

    /// Opacidad efectiva del cristal.
    pub fn opacidad_efectiva(&self) -> f64 {
        self.opacidad.unwrap_or(if escritorio_con_desenfoque() { 0.55 } else { 0.92 })
    }

    /// Lee las preferencias; si no se entienden se usan las de por defecto
    /// (y se informa del motivo).
    pub fn cargar(ruta: &Path) -> (Self, Option<String>) {
        match std::fs::read_to_string(ruta) {
            Ok(t) => match toml::from_str::<Preferencias>(&t) {
                Ok(p) => (p.saneada(), None),
                Err(e) => (Preferencias::default(), Some(format!("No se entiende {}: {e}", ruta.display()))),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Preferencias::default(), None),
            Err(e) => (Preferencias::default(), Some(format!("No se pudo leer {}: {e}", ruta.display()))),
        }
    }

    /// Valores dentro de sus límites.
    pub fn saneada(mut self) -> Self {
        if let Some(o) = self.opacidad {
            self.opacidad = Some(if o.is_finite() { o.clamp(OPACIDAD_MIN, OPACIDAD_MAX) } else { 0.55 });
        }
        self.tamano_lote = self.tamano_lote.clamp(50, 10_000);
        self.memoria_max_mib = self.memoria_max_mib.clamp(64, 65_536);
        self.sangria = self.sangria.min(8);
        self.ancho_navegador = self.ancho_navegador.clamp(ANCHO_NAVEGADOR_MIN, ANCHO_NAVEGADOR_MAX);
        self.recientes.truncate(12);
        self
    }

    /// Anota una conexión como reciente.
    pub fn anotar_reciente(&mut self, id: &str) {
        self.recientes.retain(|r| r != id);
        self.recientes.insert(0, id.to_string());
        self.recientes.truncate(12);
    }

    /// Guarda de forma atómica (temporal + renombrado, permisos 600).
    pub fn guardar(&self, ruta: &Path) -> Result<()> {
        let texto = format!(
            "# Preferencias de la interfaz de DBcontroler.\n\n{}",
            toml::to_string(self).context("no se pudieron preparar las preferencias")?
        );
        dbcontroler_motor::rutas::escribir_atomico(ruta, texto.as_bytes())
            .with_context(|| format!("no se pudo guardar {}", ruta.display()))
    }

    /// Opciones del formateador según las preferencias.
    pub fn opciones_formato(&self) -> dbcontroler_motor::sql::formato::OpcionesFormato {
        use dbcontroler_motor::sql::formato::{CasoPalabras, OpcionesFormato};
        OpcionesFormato {
            sangria: self.sangria,
            palabras_clave: if self.palabras_mayusculas { CasoPalabras::Mayusculas } else { CasoPalabras::Conservar },
            comas_delante: self.comas_delante,
            ..OpcionesFormato::default()
        }
    }

    /// Opciones de la validación según las preferencias.
    pub fn opciones_validacion(&self) -> dbcontroler_motor::sql::validacion::OpcionesValidacion {
        use dbcontroler_motor::sql::validacion::OpcionesValidacion;
        let desactivadas = crate::validaciones::CODIGOS
            .iter()
            .filter(|(c, _, _)| self.validaciones_desactivadas.iter().any(|d| d == crate::validaciones::nombre_codigo(*c)))
            .map(|(c, _, _)| *c)
            .collect();
        OpcionesValidacion { desactivadas, ..OpcionesValidacion::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ida_y_vuelta() {
        let d = tempfile::tempdir().expect("temporal");
        let ruta = Preferencias::ruta(d.path());
        let (p, aviso) = Preferencias::cargar(&ruta);
        assert_eq!(p, Preferencias::default());
        assert!(aviso.is_none());
        let mut p = Preferencias { tema: Tema::Claro, opacidad: Some(0.8), limite_filas: 50, ..Preferencias::default() };
        p.atajos.insert("ejecutar".into(), "F9".into());
        p.anotar_reciente("a");
        p.anotar_reciente("b");
        p.anotar_reciente("a");
        assert_eq!(p.recientes, vec!["a".to_string(), "b".to_string()]);
        p.guardar(&ruta).expect("guardar");
        let (leida, aviso) = Preferencias::cargar(&ruta);
        assert!(aviso.is_none());
        assert_eq!(leida, p);
    }

    #[test]
    fn valores_fuera_de_rango() {
        let d = tempfile::tempdir().expect("temporal");
        let ruta = d.path().join("interfaz.toml");
        std::fs::write(&ruta, "opacidad = 7.0\ntamano_lote = 1\n").expect("escribir");
        let (p, _) = Preferencias::cargar(&ruta);
        assert_eq!(p.opacidad, Some(OPACIDAD_MAX));
        assert_eq!(p.tamano_lote, 50);
        std::fs::write(&ruta, "esto no es toml [").expect("escribir");
        let (p, aviso) = Preferencias::cargar(&ruta);
        assert_eq!(p, Preferencias::default());
        assert!(aviso.is_some());
    }
}
