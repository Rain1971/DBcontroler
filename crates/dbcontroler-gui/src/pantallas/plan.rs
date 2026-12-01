//! Plan de ejecución visual: árbol de tarjetas de izquierda a derecha
//! dibujado con cairo, con una barra de coste relativo (verde → rojo),
//! filas estimadas y reales, avisos en rojo y el detalle del nodo elegido.
//! También en forma de árbol de texto y el plan original del servidor.

use std::cell::Cell;
use std::rc::Rc;

use dbcontroler_motor::plan::{NodoPlan, Plan};
use gtk4 as gtk;
use gtk4::prelude::*;

use crate::dibujo;
use crate::estilo::Paleta;
use crate::formato;
use crate::widgets;

const ANCHO: f64 = 240.0;
const ALTO: f64 = 92.0;
const SEP_X: f64 = 54.0;
const SEP_Y: f64 = 22.0;
const MARGEN: f64 = 24.0;

/// Nodo colocado.
#[derive(Debug, Clone)]
pub struct Caja {
    pub x: f64,
    pub y: f64,
    pub nodo: NodoPlan,
    pub padre: Option<usize>,
    /// Coste propio relativo (0 a 1).
    pub calor: f64,
    pub propio: f64,
}

/// Coste propio de un nodo: el suyo menos el de sus hijos (o el tiempo).
fn coste_propio(n: &NodoPlan) -> f64 {
    let suyo = n.tiempo_ms.or(n.coste_total).unwrap_or(0.0);
    let hijos: f64 = n.hijos.iter().map(|h| h.tiempo_ms.or(h.coste_total).unwrap_or(0.0)).sum();
    (suyo - hijos).max(0.0)
}

/// Coloca los nodos: la raíz a la izquierda, los hijos a la derecha y cada
/// padre a la altura media de sus hijos.
pub fn colocar(raiz: &NodoPlan) -> Vec<Caja> {
    fn rec(n: &NodoPlan, nivel: usize, padre: Option<usize>, fila: &mut f64, cajas: &mut Vec<Caja>) -> f64 {
        let i = cajas.len();
        cajas.push(Caja { x: MARGEN + nivel as f64 * (ANCHO + SEP_X), y: 0.0, nodo: n.clone(), padre, calor: 0.0, propio: coste_propio(n) });
        let y = if n.hijos.is_empty() {
            let y = *fila;
            *fila += ALTO + SEP_Y;
            y
        } else {
            let ys: Vec<f64> = n.hijos.iter().map(|h| rec(h, nivel + 1, Some(i), fila, cajas)).collect();
            (ys[0] + ys[ys.len() - 1]) / 2.0
        };
        cajas[i].y = y;
        y
    }
    let mut cajas = Vec::new();
    let mut fila = MARGEN;
    rec(raiz, 0, None, &mut fila, &mut cajas);
    let max = cajas.iter().map(|c| c.propio).fold(0.0_f64, f64::max);
    for c in &mut cajas {
        c.nodo.hijos.clear();
        c.calor = if max > 0.0 { c.propio / max } else { 0.0 };
    }
    cajas
}

/// Vista del plan.
pub struct VistaPlan {
    pub raiz: gtk::Box,
    area: gtk::DrawingArea,
    cajas: Vec<Caja>,
    elegido: Cell<Option<usize>>,
    detalle: gtk::Box,
}

impl VistaPlan {
    pub fn new(plan: Plan) -> Rc<VistaPlan> {
        let cajas = colocar(&plan.raiz);
        let raiz = widgets::vbox(0);
        let barra = widgets::hbox(8);
        barra.add_css_class("barra-herramientas");
        barra.append(&widgets::chip(if plan.analizado { "con tiempos reales" } else { "estimado" }, if plan.analizado { "verde" } else { "azul" }));
        if let Some(c) = plan.coste_total() {
            barra.append(&widgets::etiqueta(&format!("Coste total {}", formato::decimal(c, 1)), &["dim", "numero"]));
        }
        if let Some(t) = plan.tiempo_planificacion_ms {
            barra.append(&widgets::etiqueta(&format!("Planificación {} ms", formato::decimal(t, 2)), &["dim", "numero"]));
        }
        if let Some(t) = plan.tiempo_ejecucion_ms {
            barra.append(&widgets::etiqueta(&format!("Ejecución {} ms", formato::decimal(t, 2)), &["dim", "numero"]));
        }
        let avisos: usize = cajas.iter().map(|c| c.nodo.avisos.len()).sum();
        if avisos > 0 {
            barra.append(&widgets::chip(&formato::plural(avisos as u64, "aviso", "avisos"), "rojo"));
        }
        barra.append(&widgets::relleno());
        let pila = gtk::Stack::new();
        let selector = gtk::StackSwitcher::new();
        selector.set_stack(Some(&pila));
        barra.append(&selector);
        raiz.append(&widgets::barra_desplazable(&barra));

        let area = gtk::DrawingArea::new();
        let ancho = cajas.iter().map(|c| c.x + ANCHO).fold(0.0_f64, f64::max) + MARGEN;
        let alto = cajas.iter().map(|c| c.y + ALTO).fold(0.0_f64, f64::max) + MARGEN;
        area.set_content_width(ancho as i32);
        area.set_content_height(alto as i32);
        let s = gtk::ScrolledWindow::new();
        s.set_child(Some(&area));
        s.set_vexpand(true);
        s.set_hexpand(true);
        pila.add_titled(&s, Some("diagrama"), "Diagrama");

        // Árbol de texto.
        let lista = gtk::ListBox::new();
        lista.add_css_class("cristal");
        for c in &cajas {
            let mut nivel = 0;
            let mut p = c.padre;
            while let Some(i) = p {
                nivel += 1;
                p = cajas[i].padre;
            }
            let f = widgets::hbox(8);
            f.set_margin_start(nivel * 22);
            let punto = gtk::DrawingArea::new();
            punto.set_content_width(10);
            punto.set_content_height(10);
            let col = dibujo::calor(c.calor);
            punto.set_draw_func(move |_, cr, w, h| {
                dibujo::color(cr, col, 1.0);
                cr.arc(f64::from(w) / 2.0, f64::from(h) / 2.0, 5.0, 0.0, std::f64::consts::TAU);
                let _ = cr.fill();
            });
            punto.set_valign(gtk::Align::Center);
            f.append(&punto);
            f.append(&widgets::etiqueta(&c.nodo.operacion, &["titulo-tarjeta"]));
            if let Some(o) = &c.nodo.objeto {
                f.append(&widgets::etiqueta(o, &["acento"]));
            }
            f.append(&widgets::etiqueta(&linea_filas(&c.nodo), &["dim", "pequeno", "numero"]));
            for a in &c.nodo.avisos {
                f.append(&widgets::chip(a, "rojo"));
            }
            lista.append(&f);
        }
        pila.add_titled(&widgets::desplazable(&lista), Some("arbol"), "Árbol");

        let original = gtk::TextView::new();
        original.set_editable(false);
        original.set_monospace(true);
        original.buffer().set_text(&plan.original);
        let so = gtk::ScrolledWindow::new();
        so.set_child(Some(&original));
        pila.add_titled(&so, Some("original"), "Original");

        let detalle = widgets::vbox(8);
        detalle.add_css_class("nodo-plan-detalle");
        let sd = widgets::desplazable(&detalle);
        sd.set_size_request(300, -1);
        let cuerpo = widgets::hbox(0);
        cuerpo.append(&pila);
        cuerpo.append(&sd);
        cuerpo.set_vexpand(true);
        raiz.append(&cuerpo);

        let v = Rc::new(VistaPlan { raiz, area, cajas, elegido: Cell::new(None), detalle });
        let yo = Rc::downgrade(&v);
        v.area.set_draw_func(move |a, cr, _, _| {
            if let Some(v) = yo.upgrade() {
                v.dibujar(cr, &Paleta::de(a));
            }
        });
        let clic = gtk::GestureClick::new();
        let yo = Rc::downgrade(&v);
        clic.connect_pressed(move |_, _, x, y| {
            if let Some(v) = yo.upgrade() {
                let i = v.cajas.iter().position(|c| x >= c.x && x <= c.x + ANCHO && y >= c.y && y <= c.y + ALTO);
                v.elegir(i);
            }
        });
        v.area.add_controller(clic);
        // El nodo más costoso, elegido de entrada.
        let caro = v.cajas.iter().enumerate().max_by(|a, b| a.1.calor.partial_cmp(&b.1.calor).unwrap_or(std::cmp::Ordering::Equal)).map(|x| x.0);
        v.elegir(caro.or(Some(0)));
        v
    }

    fn elegir(&self, i: Option<usize>) {
        self.elegido.set(i);
        self.area.queue_draw();
        widgets::vaciar(&self.detalle);
        let Some(c) = i.and_then(|i| self.cajas.get(i)) else {
            self.detalle.append(&widgets::parrafo("Pulse un nodo para ver su detalle.", &["dim"]));
            return;
        };
        let n = &c.nodo;
        self.detalle.append(&widgets::etiqueta("DETALLE DEL PASO", &["etiqueta-seccion"]));
        self.detalle.append(&widgets::parrafo(&n.operacion, &["grande"]));
        self.detalle.append(&widgets::etiqueta(&n.operacion_original, &["tenue", "monoespacio", "pequeno"]));
        let mut filas = vec![];
        if let Some(o) = &n.objeto {
            filas.push(("Objeto".to_string(), o.clone()));
        }
        if let Some(o) = &n.indice {
            filas.push(("Índice".to_string(), o.clone()));
        }
        if let Some(o) = &n.condicion {
            filas.push(("Condición".to_string(), o.clone()));
        }
        if let Some(x) = n.filas_estimadas {
            filas.push(("Filas estimadas".to_string(), formato::decimal(x, 0)));
        }
        if let Some(x) = n.filas_reales {
            filas.push(("Filas reales".to_string(), formato::decimal(x, 0)));
        }
        if let Some(x) = n.bucles {
            filas.push(("Bucles".to_string(), formato::numero(x)));
        }
        if let Some(x) = n.coste_total {
            filas.push(("Coste".to_string(), format!("{} → {}", formato::decimal(n.coste_inicio.unwrap_or(0.0), 2), formato::decimal(x, 2))));
        }
        if let Some(x) = n.tiempo_ms {
            filas.push(("Tiempo".to_string(), format!("{} ms", formato::decimal(x, 3))));
        }
        filas.push(("Peso en el plan".to_string(), format!("{} %", formato::decimal(c.calor * 100.0, 0))));
        filas.extend(n.detalles.iter().cloned());
        let g = gtk::Grid::new();
        g.set_column_spacing(10);
        g.set_row_spacing(4);
        for (i, (k, v)) in filas.iter().enumerate() {
            g.attach(&widgets::etiqueta(k, &["dim", "pequeno"]), 0, i as i32, 1, 1);
            let l = widgets::parrafo(v, &["monoespacio", "pequeno"]);
            l.set_selectable(true);
            g.attach(&l, 1, i as i32, 1, 1);
        }
        self.detalle.append(&g);
        for a in &n.avisos {
            self.detalle.append(&widgets::caja_mensaje("caja-error", "dialog-warning-symbolic", a));
        }
    }

    fn dibujar(&self, cr: &gtk::cairo::Context, p: &Paleta) {
        // Líneas.
        cr.set_line_width(2.0);
        for c in &self.cajas {
            if let Some(pi) = c.padre {
                let pa = &self.cajas[pi];
                let (x0, y0) = (pa.x + ANCHO, pa.y + ALTO / 2.0);
                let (x1, y1) = (c.x, c.y + ALTO / 2.0);
                dibujo::color(cr, p.acento, 0.45);
                cr.move_to(x0, y0);
                cr.curve_to(x0 + SEP_X / 2.0, y0, x1 - SEP_X / 2.0, y1, x1, y1);
                let _ = cr.stroke();
            }
        }
        for (i, c) in self.cajas.iter().enumerate() {
            let elegido = self.elegido.get() == Some(i);
            dibujo::redondeado(cr, c.x, c.y, ANCHO, ALTO, 12.0);
            dibujo::color4(cr, p.fondo_tarjeta);
            let _ = cr.fill_preserve();
            let borde = if !c.nodo.avisos.is_empty() { (p.rojo.0, p.rojo.1, p.rojo.2, 0.9) } else if elegido { (p.acento.0, p.acento.1, p.acento.2, 0.95) } else { p.borde };
            dibujo::color4(cr, borde);
            cr.set_line_width(if elegido { 2.5 } else { 1.2 });
            let _ = cr.stroke();
            // Barra de coste.
            let col = dibujo::calor(c.calor);
            dibujo::redondeado(cr, c.x + 10.0, c.y + ALTO - 14.0, ANCHO - 20.0, 6.0, 3.0);
            dibujo::color4(cr, (p.tenue.0, p.tenue.1, p.tenue.2, 0.15));
            let _ = cr.fill();
            dibujo::redondeado(cr, c.x + 10.0, c.y + ALTO - 14.0, ((ANCHO - 20.0) * c.calor).max(6.0), 6.0, 3.0);
            dibujo::color(cr, col, 1.0);
            let _ = cr.fill();
            dibujo::color(cr, p.texto, 1.0);
            dibujo::texto_ancho(cr, c.x + 12.0, c.y + 8.0, &c.nodo.operacion, "Sans Bold 10", ANCHO - 40.0);
            if !c.nodo.avisos.is_empty() {
                dibujo::color(cr, p.rojo, 1.0);
                dibujo::texto(cr, c.x + ANCHO - 24.0, c.y + 6.0, "⚠", "Sans Bold 12");
            }
            let objeto = match (&c.nodo.objeto, &c.nodo.indice) {
                (Some(o), Some(i)) => format!("{o} · {i}"),
                (Some(o), None) => o.clone(),
                (None, Some(i)) => i.clone(),
                _ => c.nodo.condicion.clone().unwrap_or_default(),
            };
            dibujo::color(cr, p.acento, 1.0);
            dibujo::texto_ancho(cr, c.x + 12.0, c.y + 28.0, &objeto, "Sans 9", ANCHO - 24.0);
            dibujo::color4(cr, p.tenue);
            dibujo::texto_ancho(cr, c.x + 12.0, c.y + 46.0, &linea_filas(&c.nodo), "Sans 9", ANCHO - 24.0);
        }
    }
}

fn linea_filas(n: &NodoPlan) -> String {
    let mut partes = Vec::new();
    if let Some(e) = n.filas_estimadas {
        partes.push(format!("{} est.", formato::compacto(e)));
    }
    if let Some(r) = n.filas_reales {
        partes.push(format!("{} reales", formato::compacto(r)));
    }
    if let Some(t) = n.tiempo_ms {
        partes.push(format!("{} ms", formato::decimal(t, 2)));
    } else if let Some(c) = n.coste_total {
        partes.push(format!("coste {}", formato::compacto(c)));
    }
    partes.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbcontroler_motor::plan::ClaseOperacion;

    #[test]
    fn colocacion_y_calor() {
        let mut raiz = NodoPlan::nuevo(ClaseOperacion::UnionHash, "Hash Join");
        raiz.coste_total = Some(100.0);
        let mut a = NodoPlan::nuevo(ClaseOperacion::EscaneoCompleto, "Seq Scan");
        a.coste_total = Some(80.0);
        let mut b = NodoPlan::nuevo(ClaseOperacion::BusquedaIndice, "Index Scan");
        b.coste_total = Some(5.0);
        raiz.hijos = vec![a, b];
        let cajas = colocar(&raiz);
        assert_eq!(cajas.len(), 3);
        assert_eq!(cajas[1].padre, Some(0));
        assert!(cajas[1].x > cajas[0].x);
        assert!((cajas[0].y - (cajas[1].y + cajas[2].y) / 2.0).abs() < 1e-9);
        // El escaneo completo es el paso más caro.
        assert_eq!(cajas[1].calor, 1.0);
        assert!(cajas[0].calor < 0.3);
    }
}
