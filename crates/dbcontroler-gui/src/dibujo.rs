//! Ayudas para dibujar con cairo (diagrama, plan, gráficos): rectángulos
//! redondeados, colores de la paleta y texto con Pango.

use gtk4::cairo;
use gtk4::pango;

pub type Rgb = (f64, f64, f64);

pub fn color(cr: &cairo::Context, c: Rgb, a: f64) {
    cr.set_source_rgba(c.0, c.1, c.2, a);
}

pub fn color4(cr: &cairo::Context, c: (f64, f64, f64, f64)) {
    cr.set_source_rgba(c.0, c.1, c.2, c.3);
}

/// Traza un rectángulo con las esquinas redondeadas.
pub fn redondeado(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    use std::f64::consts::PI;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 1.5 * PI);
    cr.close_path();
}

/// Capa de texto con la fuente indicada («Sans 10», «Sans Bold 11»…).
pub fn capa(cr: &cairo::Context, texto: &str, fuente: &str) -> pango::Layout {
    let l = pangocairo::functions::create_layout(cr);
    l.set_font_description(Some(&pango::FontDescription::from_string(fuente)));
    l.set_text(texto);
    l
}

/// Tamaño de un texto en píxeles.
pub fn medir(cr: &cairo::Context, texto: &str, fuente: &str) -> (f64, f64) {
    let l = capa(cr, texto, fuente);
    let (w, h) = l.pixel_size();
    (f64::from(w), f64::from(h))
}

/// Dibuja un texto con su esquina superior izquierda en (x, y).
pub fn texto(cr: &cairo::Context, x: f64, y: f64, t: &str, fuente: &str) -> (f64, f64) {
    let l = capa(cr, t, fuente);
    cr.move_to(x, y);
    pangocairo::functions::show_layout(cr, &l);
    let (w, h) = l.pixel_size();
    (f64::from(w), f64::from(h))
}

/// Texto recortado a un ancho máximo con «…».
pub fn texto_ancho(cr: &cairo::Context, x: f64, y: f64, t: &str, fuente: &str, ancho: f64) {
    let l = capa(cr, t, fuente);
    l.set_width((ancho.max(1.0) * f64::from(pango::SCALE)) as i32);
    l.set_ellipsize(pango::EllipsizeMode::End);
    cr.move_to(x, y);
    pangocairo::functions::show_layout(cr, &l);
}

/// Texto centrado en (cx, cy).
pub fn texto_centrado(cr: &cairo::Context, cx: f64, cy: f64, t: &str, fuente: &str) {
    let l = capa(cr, t, fuente);
    let (w, h) = l.pixel_size();
    cr.move_to(cx - f64::from(w) / 2.0, cy - f64::from(h) / 2.0);
    pangocairo::functions::show_layout(cr, &l);
}

/// Mezcla de verde a rojo pasando por amarillo según `f` (0 a 1): coste.
pub fn calor(f: f64) -> Rgb {
    let f = f.clamp(0.0, 1.0);
    let verde = (0.651, 0.890, 0.631);
    let amarillo = (0.976, 0.886, 0.686);
    let rojo = (0.953, 0.545, 0.659);
    let mezcla = |a: Rgb, b: Rgb, t: f64| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t);
    if f < 0.5 { mezcla(verde, amarillo, f * 2.0) } else { mezcla(amarillo, rojo, (f - 0.5) * 2.0) }
}

/// Fondo del lienzo exportado (PNG/SVG): liso según el tema.
pub fn fondo_exportacion(cr: &cairo::Context, w: f64, h: f64, oscuro: bool) {
    if oscuro {
        cr.set_source_rgb(0.118, 0.106, 0.180);
    } else {
        cr.set_source_rgb(0.965, 0.957, 0.988);
    }
    cr.rectangle(0.0, 0.0, w, h);
    let _ = cr.fill();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escala_de_calor() {
        assert_eq!(calor(0.0), (0.651, 0.890, 0.631));
        assert_eq!(calor(1.0), (0.953, 0.545, 0.659));
        assert_eq!(calor(7.0), calor(1.0));
    }

    #[test]
    fn texto_en_superficie() {
        let s = cairo::ImageSurface::create(cairo::Format::ARgb32, 200, 50).expect("superficie");
        let cr = cairo::Context::new(&s).expect("contexto");
        let (w, h) = texto(&cr, 0.0, 0.0, "Pedidos", "Sans 10");
        assert!(w > 10.0 && h > 5.0);
    }
}
