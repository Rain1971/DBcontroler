//! Gráficos rápidos a partir de un resultado: barras, líneas o tarta,
//! dibujados con cairo. Se elige la columna de las etiquetas y la de los
//! valores; con muchas categorías se suman las iguales y se agrupan las
//! pequeñas en «Otros».

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use dbcontroler_motor::resultado::TablaResultados;
use dbcontroler_motor::{TipoLogico, Valor};
use gtk4 as gtk;
use gtk4::cairo;
use gtk4::glib;
use gtk4::prelude::*;

use crate::dibujo::{self, Rgb};
use crate::estilo::Paleta;
use crate::formato;
use crate::widgets;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipoGrafico {
    Barras,
    Lineas,
    Tarta,
}

/// Gráfico de un resultado.
pub struct Grafico {
    pub raiz: gtk::Box,
    area: gtk::DrawingArea,
    datos: Rc<RefCell<TablaResultados>>,
    tipo: Cell<TipoGrafico>,
    eje: Cell<usize>,
    valor: Cell<Option<usize>>,
    serie: RefCell<Vec<(String, f64)>>,
    sel_eje: gtk::DropDown,
    sel_valor: gtk::DropDown,
    numericas: RefCell<Vec<usize>>,
}

/// Número de un valor (para la serie).
pub fn numero(v: &Valor) -> Option<f64> {
    match v {
        Valor::Entero(n) => Some(*n as f64),
        Valor::EnteroSinSigno(n) => Some(*n as f64),
        Valor::Real(x) => Some(*x),
        Valor::Decimal(s) => s.parse().ok(),
        Valor::Booleano(b) => Some(if *b { 1.0 } else { 0.0 }),
        Valor::Texto(t) => t.trim().replace(',', ".").parse().ok(),
        _ => None,
    }
}

/// Serie (etiqueta, valor) de una tabla: suma las etiquetas repetidas si
/// `agrupar`, y deja como mucho `maximo` (el resto, en «Otros»).
pub fn serie(t: &TablaResultados, eje: usize, valor: Option<usize>, agrupar: bool, maximo: usize) -> Vec<(String, f64)> {
    let mut r: Vec<(String, f64)> = Vec::new();
    let mut indice: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for i in 0..t.len().min(200_000) {
        let Some(f) = t.fila(i) else { continue };
        let etiqueta = f.get(eje).map(|v| if v.es_nulo() { "(vacío)".to_string() } else { v.mostrar() }).unwrap_or_default();
        let v = match valor {
            Some(j) => f.get(j).and_then(numero).unwrap_or(0.0),
            None => 1.0,
        };
        if agrupar {
            match indice.get(&etiqueta) {
                Some(&k) => r[k].1 += v,
                None => {
                    indice.insert(etiqueta.clone(), r.len());
                    r.push((etiqueta, v));
                }
            }
        } else {
            r.push((etiqueta, v));
            if r.len() >= maximo {
                break;
            }
        }
    }
    if agrupar && r.len() > maximo {
        r.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let resto: f64 = r[maximo - 1..].iter().map(|x| x.1).sum();
        r.truncate(maximo - 1);
        r.push(("Otros".into(), resto));
    }
    r
}

impl Grafico {
    pub fn new(datos: Rc<RefCell<TablaResultados>>) -> Rc<Grafico> {
        let raiz = widgets::vbox(0);
        let barra = widgets::hbox(8);
        barra.add_css_class("barra-herramientas");
        let tipos = widgets::desplegable(&["Barras", "Líneas", "Tarta"], 0);
        let sel_eje = gtk::DropDown::from_strings(&[]);
        let sel_valor = gtk::DropDown::from_strings(&[]);
        barra.append(&widgets::etiqueta("Gráfico", &["dim"]));
        barra.append(&tipos);
        barra.append(&widgets::etiqueta("Etiquetas", &["dim"]));
        barra.append(&sel_eje);
        barra.append(&widgets::etiqueta("Valores", &["dim"]));
        barra.append(&sel_valor);
        barra.append(&widgets::relleno());
        let exportar = widgets::boton("Exportar PNG", Some("document-save-symbolic"), "cristal");
        barra.append(&exportar);
        let area = gtk::DrawingArea::new();
        area.set_vexpand(true);
        area.set_hexpand(true);
        area.add_css_class("lienzo");
        area.set_margin_start(10);
        area.set_margin_end(10);
        area.set_margin_bottom(10);
        area.set_margin_top(6);
        raiz.append(&barra);
        raiz.append(&area);
        let g = Rc::new(Grafico {
            raiz,
            area,
            datos,
            tipo: Cell::new(TipoGrafico::Barras),
            eje: Cell::new(0),
            valor: Cell::new(None),
            serie: RefCell::new(Vec::new()),
            sel_eje,
            sel_valor,
            numericas: RefCell::new(Vec::new()),
        });
        let yo = Rc::downgrade(&g);
        g.area.set_draw_func(move |a, cr, w, h| {
            if let Some(g) = yo.upgrade() {
                let p = Paleta::de(a);
                dibujar(cr, f64::from(w), f64::from(h), g.tipo.get(), &g.serie.borrow(), &g.titulo(), &p);
            }
        });
        let yo = Rc::downgrade(&g);
        tipos.connect_selected_notify(move |d| {
            if let Some(g) = yo.upgrade() {
                g.tipo.set(match d.selected() {
                    1 => TipoGrafico::Lineas,
                    2 => TipoGrafico::Tarta,
                    _ => TipoGrafico::Barras,
                });
                g.recalcular();
            }
        });
        let yo = Rc::downgrade(&g);
        g.sel_eje.connect_selected_notify(move |d| {
            if let Some(g) = yo.upgrade() {
                g.eje.set(d.selected() as usize);
                g.recalcular();
            }
        });
        let yo = Rc::downgrade(&g);
        g.sel_valor.connect_selected_notify(move |d| {
            if let Some(g) = yo.upgrade() {
                let i = d.selected() as usize;
                g.valor.set(if i == 0 { None } else { g.numericas.borrow().get(i - 1).copied() });
                g.recalcular();
            }
        });
        let yo = Rc::downgrade(&g);
        exportar.connect_clicked(move |b| {
            if let Some(g) = yo.upgrade() {
                g.exportar(b);
            }
        });
        g
    }

    fn titulo(&self) -> String {
        let d = self.datos.borrow();
        let eje = d.columnas.get(self.eje.get()).map(|c| c.nombre.clone()).unwrap_or_default();
        match self.valor.get().and_then(|j| d.columnas.get(j)) {
            Some(c) => format!("{} por {eje}", c.nombre),
            None => format!("Filas por {eje}"),
        }
    }

    /// Lee las columnas del resultado y elige las del gráfico.
    pub fn preparar(&self) {
        let d = self.datos.borrow();
        let nombres: Vec<String> = d.columnas.iter().map(|c| c.nombre.clone()).collect();
        let numericas: Vec<usize> = d
            .columnas
            .iter()
            .enumerate()
            .filter(|(_, c)| matches!(c.tipo, TipoLogico::Entero | TipoLogico::Decimal | TipoLogico::Real))
            .map(|(i, _)| i)
            .collect();
        // Etiquetas: la primera columna que no es numérica.
        let eje = (0..nombres.len()).find(|i| !numericas.contains(i)).unwrap_or(0);
        let valor = numericas.iter().copied().find(|&i| i != eje);
        drop(d);
        let refs: Vec<&str> = nombres.iter().map(String::as_str).collect();
        self.sel_eje.set_model(Some(&gtk::StringList::new(&refs)));
        let mut vals = vec!["(número de filas)".to_string()];
        vals.extend(numericas.iter().map(|&i| nombres[i].clone()));
        let vrefs: Vec<&str> = vals.iter().map(String::as_str).collect();
        self.sel_valor.set_model(Some(&gtk::StringList::new(&vrefs)));
        *self.numericas.borrow_mut() = numericas.clone();
        self.eje.set(eje);
        self.valor.set(valor);
        self.sel_eje.set_selected(eje as u32);
        self.sel_valor.set_selected(valor.and_then(|v| numericas.iter().position(|&x| x == v)).map(|p| p as u32 + 1).unwrap_or(0));
        self.recalcular();
    }

    fn recalcular(&self) {
        let d = self.datos.borrow();
        let tipo = self.tipo.get();
        let s = match tipo {
            TipoGrafico::Lineas => serie(&d, self.eje.get(), self.valor.get(), false, 2000),
            TipoGrafico::Barras => serie(&d, self.eje.get(), self.valor.get(), true, 30),
            TipoGrafico::Tarta => serie(&d, self.eje.get(), self.valor.get(), true, 10),
        };
        *self.serie.borrow_mut() = s;
        self.area.queue_draw();
    }

    fn exportar(self: &Rc<Self>, b: &gtk::Button) {
        let dialogo = gtk::FileDialog::new();
        dialogo.set_title("Exportar el gráfico");
        dialogo.set_initial_name(Some("grafico.png"));
        let ventana = b.root().and_downcast::<gtk::Window>();
        let yo = self.clone();
        dialogo.save(ventana.as_ref(), gtk::gio::Cancellable::NONE, move |r| {
            let Ok(f) = r else { return };
            let Some(ruta) = f.path() else { return };
            let p = Paleta::de(&yo.area);
            let r = (|| -> Result<(), String> {
                let s = cairo::ImageSurface::create(cairo::Format::ARgb32, 1400, 800).map_err(|e| e.to_string())?;
                let cr = cairo::Context::new(&s).map_err(|e| e.to_string())?;
                dibujo::fondo_exportacion(&cr, 1400.0, 800.0, p.oscuro);
                dibujar(&cr, 1400.0, 800.0, yo.tipo.get(), &yo.serie.borrow(), &yo.titulo(), &p);
                drop(cr);
                let mut a = std::fs::File::create(&ruta).map_err(|e| e.to_string())?;
                s.write_to_png(&mut a).map_err(|e| e.to_string())
            })();
            if let Err(e) = r {
                eprintln!("dbcontroler: no se pudo exportar el gráfico: {e}");
            }
        });
    }
}

/// Dibuja el gráfico en un contexto (pantalla o PNG).
pub fn dibujar(cr: &cairo::Context, w: f64, h: f64, tipo: TipoGrafico, serie: &[(String, f64)], titulo: &str, p: &Paleta) {
    dibujo::color(cr, p.texto, 0.95);
    dibujo::texto(cr, 20.0, 14.0, titulo, "Sans Bold 12");
    if serie.is_empty() {
        dibujo::color4(cr, p.tenue);
        dibujo::texto_centrado(cr, w / 2.0, h / 2.0, "No hay datos que dibujar: ejecute una consulta con resultados", "Sans 11");
        return;
    }
    let colores = p.series();
    match tipo {
        TipoGrafico::Tarta => tarta(cr, w, h, serie, p, &colores),
        _ => ejes(cr, w, h, tipo, serie, p, &colores),
    }
}

fn ejes(cr: &cairo::Context, w: f64, h: f64, tipo: TipoGrafico, serie: &[(String, f64)], p: &Paleta, colores: &[Rgb]) {
    let (izq, der, arriba, abajo) = (70.0, 24.0, 50.0, 70.0);
    let (aw, ah) = ((w - izq - der).max(10.0), (h - arriba - abajo).max(10.0));
    let max = serie.iter().map(|x| x.1).fold(0.0_f64, f64::max);
    let min = serie.iter().map(|x| x.1).fold(0.0_f64, f64::min);
    let rango = (max - min).max(1e-9);
    let paso = escala(rango / 5.0);
    let y_de = |v: f64| arriba + ah - (v - min) / rango * ah;
    // Rejilla.
    cr.set_line_width(1.0);
    let mut v = (min / paso).floor() * paso;
    while v <= max + paso * 0.01 {
        let y = y_de(v);
        if y >= arriba - 1.0 && y <= arriba + ah + 1.0 {
            dibujo::color4(cr, (p.tenue.0, p.tenue.1, p.tenue.2, 0.15));
            cr.move_to(izq, y);
            cr.line_to(izq + aw, y);
            let _ = cr.stroke();
            dibujo::color4(cr, p.tenue);
            let t = formato::compacto(v);
            let (tw, th) = dibujo::medir(cr, &t, "Sans 9");
            dibujo::texto(cr, izq - tw - 8.0, y - th / 2.0, &t, "Sans 9");
        }
        v += paso;
    }
    let n = serie.len();
    let hueco = aw / n as f64;
    let cada = ((n as f64) / (aw / 60.0)).ceil().max(1.0) as usize;
    match tipo {
        TipoGrafico::Barras => {
            for (i, (_, v)) in serie.iter().enumerate() {
                let x = izq + hueco * i as f64 + hueco * 0.15;
                let bw = hueco * 0.7;
                let (y0, y1) = (y_de(0.0_f64.max(min)), y_de(*v));
                let (yt, yb) = (y0.min(y1), y0.max(y1));
                let c = colores[0];
                let g = cairo::LinearGradient::new(0.0, yt, 0.0, yb);
                g.add_color_stop_rgba(0.0, c.0, c.1, c.2, 0.95);
                g.add_color_stop_rgba(1.0, p.acento2.0, p.acento2.1, p.acento2.2, 0.55);
                let _ = cr.set_source(&g);
                dibujo::redondeado(cr, x, yt, bw, (yb - yt).max(1.0), 4.0_f64.min(bw / 3.0));
                let _ = cr.fill();
                if n <= 20 {
                    dibujo::color(cr, p.texto, 0.85);
                    dibujo::texto_centrado(cr, x + bw / 2.0, yt - 10.0, &formato::compacto(*v), "Sans 8");
                }
            }
        }
        _ => {
            let c = colores[0];
            let px = |i: usize| izq + hueco * i as f64 + hueco / 2.0;
            // Área.
            cr.move_to(px(0), y_de(min.max(0.0_f64.min(max))));
            for (i, (_, v)) in serie.iter().enumerate() {
                cr.line_to(px(i), y_de(*v));
            }
            cr.line_to(px(n - 1), y_de(min.max(0.0_f64.min(max))));
            cr.close_path();
            let g = cairo::LinearGradient::new(0.0, arriba, 0.0, arriba + ah);
            g.add_color_stop_rgba(0.0, c.0, c.1, c.2, 0.35);
            g.add_color_stop_rgba(1.0, c.0, c.1, c.2, 0.0);
            let _ = cr.set_source(&g);
            let _ = cr.fill();
            // Línea.
            cr.set_line_width(2.5);
            cr.set_line_join(cairo::LineJoin::Round);
            dibujo::color(cr, c, 1.0);
            for (i, (_, v)) in serie.iter().enumerate() {
                if i == 0 {
                    cr.move_to(px(i), y_de(*v));
                } else {
                    cr.line_to(px(i), y_de(*v));
                }
            }
            let _ = cr.stroke();
            if n <= 60 {
                for (i, (_, v)) in serie.iter().enumerate() {
                    cr.arc(px(i), y_de(*v), 3.5, 0.0, std::f64::consts::TAU);
                    dibujo::color(cr, p.acento2, 1.0);
                    let _ = cr.fill();
                }
            }
        }
    }
    // Etiquetas del eje X.
    dibujo::color4(cr, p.tenue);
    for (i, (e, _)) in serie.iter().enumerate() {
        if i % cada != 0 {
            continue;
        }
        let x = izq + hueco * i as f64 + hueco / 2.0;
        cr.save().ok();
        cr.move_to(x, arriba + ah + 8.0);
        cr.translate(x, arriba + ah + 8.0);
        if n > 8 {
            cr.rotate(0.6);
            dibujo::texto(cr, 0.0, 0.0, &formato::recortar(e, 16), "Sans 8");
        } else {
            let t = formato::recortar(e, 18);
            let (tw, _) = dibujo::medir(cr, &t, "Sans 9");
            dibujo::texto(cr, -tw / 2.0, 0.0, &t, "Sans 9");
        }
        cr.restore().ok();
    }
}

/// Paso «bonito» de la escala (1, 2 o 5 por potencia de 10).
pub fn escala(bruto: f64) -> f64 {
    if bruto <= 0.0 || !bruto.is_finite() {
        return 1.0;
    }
    let p = 10f64.powf(bruto.log10().floor());
    let f = bruto / p;
    let n = if f <= 1.0 {
        1.0
    } else if f <= 2.0 {
        2.0
    } else if f <= 5.0 {
        5.0
    } else {
        10.0
    };
    n * p
}

fn tarta(cr: &cairo::Context, w: f64, h: f64, serie: &[(String, f64)], p: &Paleta, colores: &[Rgb]) {
    let total: f64 = serie.iter().map(|x| x.1.max(0.0)).sum();
    if total <= 0.0 {
        dibujo::color4(cr, p.tenue);
        dibujo::texto_centrado(cr, w / 2.0, h / 2.0, "Los valores son cero o negativos", "Sans 11");
        return;
    }
    let r = ((h - 80.0) / 2.0).min((w * 0.55) / 2.0).max(20.0);
    let (cx, cy) = (30.0 + r + 20.0, 50.0 + r);
    let mut a = -std::f64::consts::FRAC_PI_2;
    for (i, (_, v)) in serie.iter().enumerate() {
        let ang = v.max(0.0) / total * std::f64::consts::TAU;
        let c = colores[i % colores.len()];
        cr.move_to(cx, cy);
        cr.arc(cx, cy, r, a, a + ang);
        cr.close_path();
        dibujo::color(cr, c, 0.92);
        let _ = cr.fill();
        a += ang;
    }
    // Agujero central (rosquilla).
    cr.arc(cx, cy, r * 0.55, 0.0, std::f64::consts::TAU);
    let f = p.fondo_tarjeta;
    cr.set_source_rgba(f.0, f.1, f.2, 1.0);
    let _ = cr.fill();
    dibujo::color(cr, p.texto, 0.95);
    dibujo::texto_centrado(cr, cx, cy - 8.0, &formato::compacto(total), "Sans Bold 16");
    dibujo::color4(cr, p.tenue);
    dibujo::texto_centrado(cr, cx, cy + 14.0, "total", "Sans 9");
    // Leyenda.
    let lx = cx + r + 40.0;
    for (i, (e, v)) in serie.iter().enumerate() {
        let y = 60.0 + i as f64 * 24.0;
        dibujo::color(cr, colores[i % colores.len()], 1.0);
        dibujo::redondeado(cr, lx, y + 2.0, 12.0, 12.0, 3.0);
        let _ = cr.fill();
        dibujo::color(cr, p.texto, 0.9);
        let pct = v.max(0.0) / total * 100.0;
        dibujo::texto_ancho(cr, lx + 20.0, y, &format!("{}  ·  {}  ({} %)", e, formato::compacto(*v), formato::decimal(pct, 1)), "Sans 10", (w - lx - 30.0).max(50.0));
    }
}

/// Repinta (tras llegar más filas).
pub fn repintar(g: &Rc<Grafico>) {
    let g = g.clone();
    glib::idle_add_local_once(move || g.recalcular());
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbcontroler_motor::Columna;
    use std::sync::Arc;

    fn tabla() -> TablaResultados {
        let cols: Arc<[Columna]> = Arc::from(vec![
            Columna::simple("pais", "text", TipoLogico::Texto),
            Columna::simple("total", "numeric", TipoLogico::Decimal),
        ]);
        let mut t = TablaResultados::new(cols);
        t.anadir(vec![
            vec![Valor::Texto("ES".into()), Valor::Decimal("10.5".into())].into_boxed_slice(),
            vec![Valor::Texto("PT".into()), Valor::Decimal("4".into())].into_boxed_slice(),
            vec![Valor::Texto("ES".into()), Valor::Decimal("1".into())].into_boxed_slice(),
        ]);
        t
    }

    #[test]
    fn serie_agrupada() {
        let s = serie(&tabla(), 0, Some(1), true, 10);
        assert_eq!(s, vec![("ES".to_string(), 11.5), ("PT".to_string(), 4.0)]);
        let s = serie(&tabla(), 0, None, true, 10);
        assert_eq!(s[0], ("ES".to_string(), 2.0));
        // Caben las dos etiquetas: no hace falta «Otros».
        let s = serie(&tabla(), 0, Some(1), true, 2);
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].0, "PT");
        // Con una tercera etiqueta, la más pequeña va a «Otros».
        let mut t = tabla();
        t.anadir(vec![vec![Valor::Texto("FR".into()), Valor::Decimal("2".into())].into_boxed_slice()]);
        let s = serie(&t, 0, Some(1), true, 2);
        assert_eq!(s, vec![("ES".to_string(), 11.5), ("Otros".to_string(), 6.0)]);
    }

    #[test]
    fn pasos_de_escala() {
        assert_eq!(escala(0.0), 1.0);
        assert_eq!(escala(3.0), 5.0);
        assert_eq!(escala(17.0), 20.0);
        assert_eq!(escala(0.12), 0.2);
    }

    #[test]
    fn dibuja_en_png() {
        let s = cairo::ImageSurface::create(cairo::Format::ARgb32, 400, 300).expect("superficie");
        let cr = cairo::Context::new(&s).expect("contexto");
        let datos = serie(&tabla(), 0, Some(1), true, 10);
        for t in [TipoGrafico::Barras, TipoGrafico::Lineas, TipoGrafico::Tarta] {
            dibujar(&cr, 400.0, 300.0, t, &datos, "prueba", &Paleta::oscura());
        }
    }
}
