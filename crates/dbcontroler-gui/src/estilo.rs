//! Hojas de estilo: la propia (incluida en el ejecutable), la que depende
//! de las preferencias (opacidad del cristal y fuente del editor) y la del
//! usuario (`$XDG_CONFIG_HOME/dbcontroler/estilo.css`), que se carga encima
//! de todo para poder retocar cualquier regla.
//!
//! El tema «Sistema» sigue al escritorio: GTK 4.20 y posteriores leen el
//! esquema de color del portal (`gtk-interface-color-scheme`); antes se
//! mira `gtk-application-prefer-dark-theme` y el nombre del tema.

use std::cell::RefCell;
use std::path::Path;

use gtk4 as gtk;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::preferencias::{Preferencias, Tema, TemaEfectivo};

const CSS: &str = include_str!("estilo.css");

thread_local! {
    static DINAMICO: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
}

/// Carga los estilos en la pantalla por defecto. Devuelve el aviso del
/// estilo del usuario si no se pudo leer.
pub fn cargar(carpeta_config: &Path, prefs: &Preferencias) -> Option<String> {
    let Some(pantalla) = gdk::Display::default() else {
        return Some("no hay pantalla".into());
    };
    let base = gtk::CssProvider::new();
    base.load_from_string(CSS);
    gtk::style_context_add_provider_for_display(&pantalla, &base, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);

    let dinamico = gtk::CssProvider::new();
    gtk::style_context_add_provider_for_display(&pantalla, &dinamico, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
    DINAMICO.with(|o| *o.borrow_mut() = Some(dinamico));
    aplicar(prefs);

    let propio = carpeta_config.join("estilo.css");
    if propio.exists() {
        match std::fs::read_to_string(&propio) {
            Ok(t) => {
                let usuario = gtk::CssProvider::new();
                usuario.load_from_string(&t);
                gtk::style_context_add_provider_for_display(&pantalla, &usuario, gtk::STYLE_PROVIDER_PRIORITY_USER);
                None
            }
            Err(e) => Some(format!("No se pudo leer {}: {e}", propio.display())),
        }
    } else {
        None
    }
}

/// Reglas que dependen de las preferencias.
pub fn css_dinamico(prefs: &Preferencias) -> String {
    let a = prefs.opacidad_efectiva();
    let panel = (a * 0.55).clamp(0.12, 0.75);
    let mut css = format!(
        "window.dbcontroler.oscuro {{ background-color: rgba(24, 20, 36, {a:.3}); }}\n\
         window.dbcontroler.claro {{ background-color: rgba(246, 244, 252, {a:.3}); }}\n\
         window.dbcontroler.oscuro .panel {{ background-color: rgba(28, 24, 40, {panel:.3}); }}\n"
    );
    if let Some((familia, tamano)) = fuente_css(&prefs.fuente_editor) {
        css.push_str(&format!(
            "textview.editor, textview.editor > text, .sql-vivo, .sql-vivo > text {{ font-family: \"{familia}\"; font-size: {tamano}pt; }}\n"
        ));
    }
    css
}

/// Familia y tamaño de una descripción de Pango («JetBrains Mono 12»).
pub fn fuente_css(descripcion: &str) -> Option<(String, f64)> {
    let d = descripcion.trim();
    if d.is_empty() {
        return None;
    }
    let fd = gtk::pango::FontDescription::from_string(d);
    let familia = fd.family()?.to_string().replace('"', "");
    let tamano = if fd.size() > 0 { f64::from(fd.size()) / f64::from(gtk::pango::SCALE) } else { 12.0 };
    Some((familia, tamano))
}

/// Aplica de nuevo las preferencias (tras cambiarlas en Ajustes).
pub fn aplicar(prefs: &Preferencias) {
    DINAMICO.with(|o| {
        if let Some(p) = o.borrow().as_ref() {
            p.load_from_string(&css_dinamico(prefs));
        }
    });
}

/// Tema efectivo: el elegido o, con «Sistema», el del escritorio.
pub fn tema_efectivo(tema: Tema) -> TemaEfectivo {
    match tema {
        Tema::Oscuro => TemaEfectivo::Oscuro,
        Tema::Claro => TemaEfectivo::Claro,
        Tema::Sistema => {
            if sistema_oscuro() {
                TemaEfectivo::Oscuro
            } else {
                TemaEfectivo::Claro
            }
        }
    }
}

/// ¿El escritorio pide un tema oscuro? Sin información, se elige oscuro
/// (el cristal oscuro es el aspecto principal de la aplicación).
fn sistema_oscuro() -> bool {
    let Some(ajustes) = gtk::Settings::default() else { return true };
    if ajustes.find_property("gtk-interface-color-scheme").is_some() {
        let v = ajustes.property_value("gtk-interface-color-scheme");
        if let Some((_, valor)) = glib::EnumValue::from_value(&v) {
            match valor.nick() {
                "dark" => return true,
                "light" => return false,
                _ => {}
            }
        }
    }
    if ajustes.is_gtk_application_prefer_dark_theme() {
        return true;
    }
    match ajustes.gtk_theme_name() {
        Some(n) if n.to_ascii_lowercase().contains("dark") => true,
        Some(_) => std::env::var("GTK_THEME").map(|t| t.to_ascii_lowercase().contains("dark")).unwrap_or(true),
        None => true,
    }
}

/// Pone en una ventana las clases del tema y pide a GTK la variante del
/// tema que corresponde (para los controles que no estiliza la hoja).
pub fn tema_en(ventana: &impl IsA<gtk::Widget>, tema: TemaEfectivo) {
    let w = ventana.upcast_ref::<gtk::Widget>();
    w.remove_css_class("oscuro");
    w.remove_css_class("claro");
    w.add_css_class(tema.clase());
}

/// Llama a `f` cuando el escritorio cambia de esquema de color.
pub fn al_cambiar_sistema(f: impl Fn() + 'static) {
    let Some(ajustes) = gtk::Settings::default() else { return };
    let f = std::rc::Rc::new(f);
    for p in ["gtk-application-prefer-dark-theme", "gtk-theme-name", "gtk-interface-color-scheme"] {
        if ajustes.find_property(p).is_some() {
            let f = f.clone();
            ajustes.connect_notify_local(Some(p), move |_, _| f());
        }
    }
}

/// Colores de la paleta según el tema (para lo que se dibuja con cairo).
#[derive(Debug, Clone, Copy)]
pub struct Paleta {
    pub texto: (f64, f64, f64),
    pub tenue: (f64, f64, f64, f64),
    pub fondo_tarjeta: (f64, f64, f64, f64),
    pub borde: (f64, f64, f64, f64),
    pub acento: (f64, f64, f64),
    pub acento2: (f64, f64, f64),
    pub verde: (f64, f64, f64),
    pub amarillo: (f64, f64, f64),
    pub naranja: (f64, f64, f64),
    pub rojo: (f64, f64, f64),
    pub azul: (f64, f64, f64),
    pub turquesa: (f64, f64, f64),
    pub oscuro: bool,
}

impl Paleta {
    pub fn de(widget: &impl IsA<gtk::Widget>) -> Paleta {
        let claro = widget.upcast_ref::<gtk::Widget>().root().is_some_and(|r| r.has_css_class("claro"));
        if claro { Paleta::clara() } else { Paleta::oscura() }
    }

    pub fn oscura() -> Paleta {
        Paleta {
            texto: hex("#e6e3f5"),
            tenue: (0.90, 0.89, 0.96, 0.55),
            fondo_tarjeta: (0.12, 0.10, 0.17, 0.92),
            borde: (1.0, 1.0, 1.0, 0.16),
            acento: hex("#b4befe"),
            acento2: hex("#cba6f7"),
            verde: hex("#a6e3a1"),
            amarillo: hex("#f9e2af"),
            naranja: hex("#fab387"),
            rojo: hex("#f38ba8"),
            azul: hex("#89b4fa"),
            turquesa: hex("#94e2d5"),
            oscuro: true,
        }
    }

    pub fn clara() -> Paleta {
        Paleta {
            texto: hex("#2a2540"),
            tenue: (0.16, 0.15, 0.25, 0.60),
            fondo_tarjeta: (1.0, 1.0, 1.0, 0.94),
            borde: (0.24, 0.20, 0.39, 0.18),
            acento: hex("#7287fd"),
            acento2: hex("#8839ef"),
            verde: hex("#40a02b"),
            amarillo: hex("#df8e1d"),
            naranja: hex("#fe640b"),
            rojo: hex("#d20f39"),
            azul: hex("#1e66f5"),
            turquesa: hex("#179299"),
            oscuro: false,
        }
    }

    /// Colores para series de gráficos.
    pub fn series(&self) -> [(f64, f64, f64); 8] {
        [self.azul, self.acento2, self.turquesa, self.naranja, self.verde, self.rojo, self.amarillo, self.acento]
    }
}

/// Color `#rrggbb` a componentes de 0 a 1 (gris si no se entiende).
pub fn hex(c: &str) -> (f64, f64, f64) {
    let c = c.trim_start_matches('#');
    if c.len() != 6 {
        return (0.6, 0.6, 0.6);
    }
    let v = |i: usize| u8::from_str_radix(&c[i..i + 2], 16).map(|x| f64::from(x) / 255.0).unwrap_or(0.6);
    (v(0), v(2), v(4))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opacidad_y_fuente_en_css() {
        let p = Preferencias { opacidad: Some(0.7), fuente_editor: "JetBrains Mono 14".into(), ..Preferencias::default() };
        let css = css_dinamico(&p);
        assert!(css.contains("rgba(24, 20, 36, 0.700)"));
        assert!(css.contains("window.dbcontroler.claro"));
        assert!(css.contains("font-family: \"JetBrains Mono\"; font-size: 14pt"));
    }

    #[test]
    fn la_hoja_propia_tiene_reglas_basicas() {
        for clase in [".tarjeta", ".panel", "columnview.cuadricula", ".celda.nulo", "popover.completado", "window.dbcontroler.claro", ".chip.produccion"] {
            assert!(CSS.contains(clase), "falta {clase}");
        }
    }

    #[test]
    fn colores() {
        assert_eq!(hex("#ff0000"), (1.0, 0.0, 0.0));
        assert_eq!(hex("nada"), (0.6, 0.6, 0.6));
    }
}
