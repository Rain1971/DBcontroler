//! Diagrama de relaciones (ER) interactivo dibujado con cairo: las tablas
//! del esquema como tarjetas y las claves foráneas como líneas (pata de
//! gallo en la tabla hija). Distribución automática por capas (Sugiyama
//! sencillo), arrastrar tablas, mover el lienzo, zoom con la rueda y
//! exportar a PNG o SVG.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use dbcontroler_motor::fachada::IdConexion;
use dbcontroler_motor::introspeccion::{RefObjeto, TipoObjeto};
use dbcontroler_motor::resultado::normalizar;
use dbcontroler_motor::sql::{Catalogo, TipoTablaCat};
use gtk4 as gtk;
use gtk4::cairo;
use gtk4::prelude::*;

use crate::app::{App, ConexionUi, Pestana};
use crate::dibujo;
use crate::estilo::Paleta;
use crate::widgets::{self, TipoAviso};

const FILA: f64 = 20.0;
const CABECERA: f64 = 30.0;
const MAX_COLUMNAS: usize = 24;

#[derive(Debug, Clone)]
pub struct TablaDiag {
    pub nombre: String,
    pub esquema: Option<String>,
    pub vista: bool,
    /// (nombre, tipo, clave primaria, clave foránea)
    pub columnas: Vec<(String, String, bool, bool)>,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone)]
pub struct Relacion {
    pub hija: usize,
    pub fila_hija: usize,
    pub madre: usize,
    pub fila_madre: usize,
}

/// Tablas y relaciones de un esquema del catálogo.
pub fn modelo(cat: &Catalogo, esquema: Option<&str>) -> (Vec<TablaDiag>, Vec<Relacion>) {
    let elegidas: Vec<_> = cat
        .tablas
        .iter()
        .filter(|t| match esquema {
            Some(e) => t.tabla.esquema.as_deref() == Some(e),
            None => cat.esquema_por_defecto.is_none() || t.tabla.esquema == cat.esquema_por_defecto || t.tabla.esquema.is_none(),
        })
        .take(250)
        .collect();
    let mut tablas: Vec<TablaDiag> = elegidas
        .iter()
        .map(|t| TablaDiag {
            nombre: t.tabla.nombre.clone(),
            esquema: t.tabla.esquema.clone(),
            vista: t.tipo != TipoTablaCat::Tabla,
            columnas: t
                .columnas
                .iter()
                .map(|c| (c.nombre.clone(), c.tipo.clone(), c.en_clave_primaria, t.foraneas.iter().any(|f| f.columnas.contains(&c.nombre))))
                .collect(),
            x: 0.0,
            y: 0.0,
            w: 180.0,
            h: 0.0,
        })
        .collect();
    let mut rels = Vec::new();
    for (i, t) in elegidas.iter().enumerate() {
        for f in &t.foraneas {
            let Some(j) = elegidas.iter().position(|o| o.tabla.nombre == f.destino.nombre && (f.destino.esquema.is_none() || o.tabla.esquema == f.destino.esquema))
            else {
                continue;
            };
            let fila = |cols: &[(String, String, bool, bool)], n: Option<&String>| n.and_then(|n| cols.iter().position(|c| &c.0 == n)).unwrap_or(0).min(MAX_COLUMNAS);
            rels.push(Relacion {
                hija: i,
                fila_hija: fila(&tablas[i].columnas, f.columnas.first()),
                madre: j,
                fila_madre: fila(&tablas[j].columnas, f.columnas_destino.first()),
            });
        }
    }
    for t in &mut tablas {
        let n = t.columnas.len().min(MAX_COLUMNAS) + usize::from(t.columnas.len() > MAX_COLUMNAS);
        t.h = CABECERA + n as f64 * FILA + 8.0;
    }
    (tablas, rels)
}

/// Distribución por capas: las tablas referenciadas a la izquierda y sus
/// hijas a la derecha; dentro de cada capa, ordenadas por el baricentro de
/// sus madres para cruzar menos líneas.
pub fn distribuir(tablas: &mut [TablaDiag], rels: &[Relacion]) {
    let n = tablas.len();
    if n == 0 {
        return;
    }
    let mut capa = vec![0usize; n];
    for _ in 0..n.min(30) {
        let mut cambio = false;
        for r in rels.iter().filter(|r| r.hija != r.madre) {
            if capa[r.hija] < capa[r.madre] + 1 && capa[r.madre] + 1 < n {
                capa[r.hija] = capa[r.madre] + 1;
                cambio = true;
            }
        }
        if !cambio {
            break;
        }
    }
    // Las tablas sin relaciones van en una columna aparte al final.
    let sueltas: Vec<usize> = (0..n).filter(|&i| !rels.iter().any(|r| r.hija == i || r.madre == i)).collect();
    let max_capa = (0..n).filter(|i| !sueltas.contains(i)).map(|i| capa[i]).max().unwrap_or(0);
    for &i in &sueltas {
        capa[i] = if sueltas.len() == n { 0 } else { max_capa + 1 };
    }
    let num_capas = capa.iter().max().copied().unwrap_or(0) + 1;
    let mut capas: Vec<Vec<usize>> = vec![Vec::new(); num_capas];
    for i in 0..n {
        capas[capa[i]].push(i);
    }
    for c in &mut capas {
        c.sort_by(|a, b| tablas[*a].nombre.cmp(&tablas[*b].nombre));
    }
    // Baricentros (dos pasadas).
    for _ in 0..2 {
        for k in 1..num_capas {
            let anteriores: Vec<usize> = capas[k - 1].clone();
            let pos = |t: usize| anteriores.iter().position(|x| *x == t).map(|p| p as f64);
            capas[k].sort_by(|a, b| {
                let bar = |t: usize| {
                    let v: Vec<f64> = rels.iter().filter(|r| r.hija == t).filter_map(|r| pos(r.madre)).collect();
                    if v.is_empty() { f64::MAX } else { v.iter().sum::<f64>() / v.len() as f64 }
                };
                bar(*a).partial_cmp(&bar(*b)).unwrap_or(std::cmp::Ordering::Equal)
            });
        }
    }
    let mut x = 40.0;
    for c in &capas {
        // Una capa muy alta se parte en columnas.
        let mut y = 40.0;
        let mut ancho: f64 = 0.0;
        for &i in c {
            if y > 1400.0 {
                x += ancho + 50.0;
                y = 40.0;
                ancho = 0.0;
            }
            tablas[i].x = x;
            tablas[i].y = y;
            y += tablas[i].h + 32.0;
            ancho = ancho.max(tablas[i].w);
        }
        x += ancho + 110.0;
    }
}

pub struct PestanaDiagrama {
    app: Weak<App>,
    raiz: gtk::Box,
    c: Rc<ConexionUi>,
    area: gtk::DrawingArea,
    tablas: RefCell<Vec<TablaDiag>>,
    rels: RefCell<Vec<Relacion>>,
    zoom: Cell<f64>,
    desp: Cell<(f64, f64)>,
    /// Arrastre: (tabla o None para mover el lienzo, posición inicial).
    arrastre: Cell<Option<(Option<usize>, f64, f64)>>,
    elegida: Cell<Option<usize>>,
    buscada: RefCell<String>,
    /// Base de la que son las tablas (`None` = la de la conexión).
    base: Option<String>,
    esquema: Option<String>,
}

/// Abre el diagrama de un esquema de una base (`None` = la de la conexión):
/// con el catálogo de esa base, que se pide si aún no se tiene.
pub fn abrir(app: &Rc<App>, c: &Rc<ConexionUi>, base: Option<String>, esquema: Option<String>) {
    let base = base.filter(|_| c.motor() != dbcontroler_motor::Motor::Sqlite).or_else(|| c.base_trabajo());
    let (a, c2, b2) = (app.clone(), c.clone(), base.clone());
    app.con_catalogo_de(c, base.as_deref(), move |cat| construir(&a, &c2, b2, esquema, cat));
}

fn construir(app: &Rc<App>, c: &Rc<ConexionUi>, base: Option<String>, esquema: Option<String>, cat: std::sync::Arc<Catalogo>) {
    let raiz = widgets::vbox(0);
    let barra = widgets::hbox(6);
    barra.add_css_class("barra-herramientas");
    let buscar = gtk::SearchEntry::new();
    buscar.set_placeholder_text(Some("Buscar una tabla…"));
    barra.append(&buscar);
    let info = widgets::etiqueta("", &["dim", "pequeno"]);
    info.set_hexpand(true);
    barra.append(&info);
    let menos = widgets::boton_icono("zoom-out-symbolic", "Alejar");
    let mas = widgets::boton_icono("zoom-in-symbolic", "Acercar");
    let ajustar = widgets::boton_icono("zoom-fit-best-symbolic", "Ver todo");
    let distribuir_b = widgets::boton("Distribuir", Some("view-grid-symbolic"), "cristal");
    let exportar = widgets::boton_menu("document-save-symbolic", Some("Exportar"), "Exportar el diagrama", vec![]);
    for w in [&menos, &mas, &ajustar] {
        barra.append(w);
    }
    barra.append(&distribuir_b);
    barra.append(&exportar);
    raiz.append(&widgets::barra_desplazable(&barra));
    let area = gtk::DrawingArea::new();
    area.set_vexpand(true);
    area.set_hexpand(true);
    area.add_css_class("lienzo");
    area.set_margin_start(8);
    area.set_margin_end(8);
    area.set_margin_bottom(8);
    area.set_focusable(true);
    raiz.append(&area);
    let ayuda = widgets::etiqueta("Arrastre las tablas o el fondo · rueda para acercar · doble clic en una tabla para ver sus datos", &["tenue", "pequeno"]);
    ayuda.set_margin_start(12);
    ayuda.set_margin_bottom(6);
    raiz.append(&ayuda);

    let (mut tablas, rels) = modelo(&cat, esquema.as_deref());
    medir(&mut tablas);
    distribuir(&mut tablas, &rels);
    info.set_text(&format!(
        "{} · {}",
        crate::formato::plural(tablas.len() as u64, "tabla", "tablas"),
        crate::formato::plural(rels.len() as u64, "relación", "relaciones")
    ));
    let p = Rc::new(PestanaDiagrama {
        app: Rc::downgrade(app),
        raiz,
        c: c.clone(),
        area,
        tablas: RefCell::new(tablas),
        rels: RefCell::new(rels),
        zoom: Cell::new(1.0),
        desp: Cell::new((0.0, 0.0)),
        arrastre: Cell::new(None),
        elegida: Cell::new(None),
        buscada: RefCell::new(String::new()),
        base,
        esquema,
    });
    // Menú de exportación.
    {
        let yo = Rc::downgrade(&p);
        let yo2 = yo.clone();
        let pop = widgets::popover_acciones(vec![
            ("Imagen PNG…".into(), "image-x-generic-symbolic", Rc::new(move || {
                if let Some(p) = yo.upgrade() {
                    p.exportar(false);
                }
            })),
            ("Dibujo SVG…".into(), "image-x-generic-symbolic", Rc::new(move || {
                if let Some(p) = yo2.upgrade() {
                    p.exportar(true);
                }
            })),
        ]);
        exportar.set_popover(Some(&pop));
    }
    let yo = Rc::downgrade(&p);
    p.area.set_draw_func(move |a, cr, _, _| {
        if let Some(p) = yo.upgrade() {
            let (dx, dy) = p.desp.get();
            cr.translate(dx, dy);
            cr.scale(p.zoom.get(), p.zoom.get());
            p.dibujar(cr, &Paleta::de(a));
        }
    });
    let zoom = |f: f64| {
        let yo = Rc::downgrade(&p);
        move |_: &gtk::Button| {
            if let Some(p) = yo.upgrade() {
                let (w, h) = (f64::from(p.area.width()), f64::from(p.area.height()));
                p.zoom_en(f, w / 2.0, h / 2.0);
            }
        }
    };
    menos.connect_clicked(zoom(1.0 / 1.25));
    mas.connect_clicked(zoom(1.25));
    {
        let yo = Rc::downgrade(&p);
        ajustar.connect_clicked(move |_| {
            if let Some(p) = yo.upgrade() {
                p.ajustar();
            }
        });
        let yo = Rc::downgrade(&p);
        distribuir_b.connect_clicked(move |_| {
            if let Some(p) = yo.upgrade() {
                let rels = p.rels.borrow().clone();
                distribuir(&mut p.tablas.borrow_mut(), &rels);
                p.ajustar();
            }
        });
        let yo = Rc::downgrade(&p);
        buscar.connect_search_changed(move |b| {
            let Some(p) = yo.upgrade() else { return };
            let q = normalizar(b.text().trim());
            *p.buscada.borrow_mut() = q.clone();
            if !q.is_empty() {
                let i = p.tablas.borrow().iter().position(|t| normalizar(&t.nombre).contains(&q));
                if let Some(i) = i {
                    p.elegida.set(Some(i));
                    p.centrar(i);
                }
            }
            p.area.queue_draw();
        });
    }
    // Arrastrar.
    let arr = gtk::GestureDrag::new();
    let yo = Rc::downgrade(&p);
    arr.connect_drag_begin(move |_, x, y| {
        let Some(p) = yo.upgrade() else { return };
        let (wx, wy) = p.a_mundo(x, y);
        let i = p.tabla_en(wx, wy);
        p.elegida.set(i);
        let inicio = match i {
            Some(i) => {
                let t = &p.tablas.borrow()[i];
                (t.x, t.y)
            }
            None => p.desp.get(),
        };
        p.arrastre.set(Some((i, inicio.0, inicio.1)));
        p.area.queue_draw();
    });
    let yo = Rc::downgrade(&p);
    arr.connect_drag_update(move |_, dx, dy| {
        let Some(p) = yo.upgrade() else { return };
        match p.arrastre.get() {
            Some((Some(i), x0, y0)) => {
                let z = p.zoom.get();
                let mut t = p.tablas.borrow_mut();
                t[i].x = x0 + dx / z;
                t[i].y = y0 + dy / z;
            }
            Some((None, x0, y0)) => p.desp.set((x0 + dx, y0 + dy)),
            None => {}
        }
        p.area.queue_draw();
    });
    let yo = Rc::downgrade(&p);
    arr.connect_drag_end(move |_, _, _| {
        if let Some(p) = yo.upgrade() {
            p.arrastre.set(None);
        }
    });
    p.area.add_controller(arr);
    // Doble clic: abrir la tabla.
    let clic = gtk::GestureClick::new();
    let yo = Rc::downgrade(&p);
    clic.connect_pressed(move |_, n, x, y| {
        let Some(p) = yo.upgrade() else { return };
        if n != 2 {
            return;
        }
        let (wx, wy) = p.a_mundo(x, y);
        if let Some(i) = p.tabla_en(wx, wy)
            && let Some(app) = p.app.upgrade()
        {
            let t = p.tablas.borrow()[i].clone();
            // De la base del diagrama, no de la de la sesión.
            let o = RefObjeto { base: None, esquema: t.esquema, nombre: t.nombre, tipo: if t.vista { TipoObjeto::Vista } else { TipoObjeto::Tabla } };
            let o = p.c.con_base(o, p.base.as_deref());
            crate::pantallas::tabla::abrir(&app, &p.c, o, "datos");
        }
    });
    p.area.add_controller(clic);
    // Rueda: zoom alrededor del puntero.
    let rueda = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
    let movil = gtk::EventControllerMotion::new();
    let puntero = Rc::new(Cell::new((0.0, 0.0)));
    {
        let pu = puntero.clone();
        movil.connect_motion(move |_, x, y| pu.set((x, y)));
    }
    p.area.add_controller(movil);
    let yo = Rc::downgrade(&p);
    rueda.connect_scroll(move |_, _, dy| {
        if let Some(p) = yo.upgrade() {
            let (x, y) = puntero.get();
            p.zoom_en(if dy < 0.0 { 1.12 } else { 1.0 / 1.12 }, x, y);
        }
        gtk::glib::Propagation::Stop
    });
    p.area.add_controller(rueda);
    app.anadir_pestana(p.clone());
    // Se encuadra el diagrama en cuanto el lienzo tiene su tamaño real.
    let yo = Rc::downgrade(&p);
    let primero = std::cell::Cell::new(true);
    p.area.connect_resize(move |_, w, h| {
        if w > 300 && h > 200 && primero.replace(false) {
            if let Some(p) = yo.upgrade() {
                p.ajustar();
            }
        }
    });
    let p2 = p.clone();
    gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || p2.ajustar());
}

/// Anchura de cada tabla según sus textos.
fn medir(tablas: &mut [TablaDiag]) {
    let Ok(s) = cairo::ImageSurface::create(cairo::Format::ARgb32, 4, 4) else { return };
    let Ok(cr) = cairo::Context::new(&s) else { return };
    for t in tablas {
        let mut w = dibujo::medir(&cr, &t.nombre, "Sans Bold 10").0 + 40.0;
        for (n, tipo, _, _) in t.columnas.iter().take(MAX_COLUMNAS) {
            let a = dibujo::medir(&cr, n, "Sans 9").0 + dibujo::medir(&cr, tipo, "Sans 8").0 + 52.0;
            w = w.max(a);
        }
        t.w = w.clamp(150.0, 360.0);
    }
}

impl PestanaDiagrama {
    fn a_mundo(&self, x: f64, y: f64) -> (f64, f64) {
        let (dx, dy) = self.desp.get();
        let z = self.zoom.get();
        ((x - dx) / z, (y - dy) / z)
    }

    fn tabla_en(&self, x: f64, y: f64) -> Option<usize> {
        self.tablas.borrow().iter().rposition(|t| x >= t.x && x <= t.x + t.w && y >= t.y && y <= t.y + t.h)
    }

    fn zoom_en(&self, f: f64, x: f64, y: f64) {
        let z0 = self.zoom.get();
        let z = (z0 * f).clamp(0.15, 3.0);
        let (dx, dy) = self.desp.get();
        let (wx, wy) = ((x - dx) / z0, (y - dy) / z0);
        self.zoom.set(z);
        self.desp.set((x - wx * z, y - wy * z));
        self.area.queue_draw();
    }

    fn limites(&self) -> (f64, f64, f64, f64) {
        let t = self.tablas.borrow();
        if t.is_empty() {
            return (0.0, 0.0, 100.0, 100.0);
        }
        let x0 = t.iter().map(|t| t.x).fold(f64::MAX, f64::min);
        let y0 = t.iter().map(|t| t.y).fold(f64::MAX, f64::min);
        let x1 = t.iter().map(|t| t.x + t.w).fold(f64::MIN, f64::max);
        let y1 = t.iter().map(|t| t.y + t.h).fold(f64::MIN, f64::max);
        (x0, y0, x1, y1)
    }

    fn ajustar(&self) {
        let (x0, y0, x1, y1) = self.limites();
        let (w, h) = (f64::from(self.area.width()).max(200.0), f64::from(self.area.height()).max(200.0));
        let z = ((w - 40.0) / (x1 - x0).max(1.0)).min((h - 40.0) / (y1 - y0).max(1.0)).clamp(0.15, 1.2);
        self.zoom.set(z);
        self.desp.set(((w - (x1 - x0) * z) / 2.0 - x0 * z, (h - (y1 - y0) * z) / 2.0 - y0 * z));
        self.area.queue_draw();
    }

    fn centrar(&self, i: usize) {
        let t = self.tablas.borrow()[i].clone();
        let z = self.zoom.get().max(0.8);
        self.zoom.set(z);
        let (w, h) = (f64::from(self.area.width()), f64::from(self.area.height()));
        self.desp.set((w / 2.0 - (t.x + t.w / 2.0) * z, h / 2.0 - (t.y + t.h / 2.0) * z));
    }

    fn dibujar(&self, cr: &cairo::Context, p: &Paleta) {
        let tablas = self.tablas.borrow();
        let rels = self.rels.borrow();
        let elegida = self.elegida.get();
        let buscada = self.buscada.borrow();
        if tablas.is_empty() {
            dibujo::color4(cr, p.tenue);
            dibujo::texto(cr, 40.0, 40.0, "No hay tablas en este esquema (o el catálogo aún se está cargando).", "Sans 11");
            return;
        }
        // Relaciones.
        for r in rels.iter() {
            let (h, m) = (&tablas[r.hija], &tablas[r.madre]);
            let destacada = elegida.is_some_and(|e| e == r.hija || e == r.madre);
            let yh = h.y + CABECERA + (r.fila_hija as f64 + 0.5) * FILA;
            let ym = m.y + CABECERA + (r.fila_madre as f64 + 0.5) * FILA;
            let (xh, xm, sh, sm) = if h.x > m.x + m.w / 2.0 {
                (h.x, m.x + m.w, -1.0, 1.0)
            } else if h.x + h.w < m.x {
                (h.x + h.w, m.x, 1.0, -1.0)
            } else {
                (h.x, m.x, -1.0, -1.0)
            };
            let c = if destacada { p.acento2 } else { p.acento };
            dibujo::color(cr, c, if destacada { 0.95 } else { 0.55 });
            cr.set_line_width(if destacada { 2.4 } else { 1.5 });
            let curva = 60.0_f64.max((xh - xm).abs() / 2.5);
            cr.move_to(xh, yh);
            cr.curve_to(xh + sh * curva, yh, xm + sm * curva, ym, xm, ym);
            let _ = cr.stroke();
            // Pata de gallo (muchos) en la hija y barra (uno) en la madre.
            cr.move_to(xh + sh * 12.0, yh);
            cr.line_to(xh, yh - 6.0);
            cr.move_to(xh + sh * 12.0, yh);
            cr.line_to(xh, yh + 6.0);
            cr.move_to(xm + sm * 8.0, ym - 6.0);
            cr.line_to(xm + sm * 8.0, ym + 6.0);
            let _ = cr.stroke();
        }
        // Tablas.
        for (i, t) in tablas.iter().enumerate() {
            let marcada = elegida == Some(i) || (!buscada.is_empty() && normalizar(&t.nombre).contains(buscada.as_str()));
            cr.save().ok();
            dibujo::redondeado(cr, t.x + 2.0, t.y + 4.0, t.w, t.h, 10.0);
            cr.set_source_rgba(0.0, 0.0, 0.0, if p.oscuro { 0.35 } else { 0.10 });
            let _ = cr.fill();
            dibujo::redondeado(cr, t.x, t.y, t.w, t.h, 10.0);
            dibujo::color4(cr, p.fondo_tarjeta);
            let _ = cr.fill_preserve();
            if marcada {
                dibujo::color(cr, p.acento2, 1.0);
                cr.set_line_width(2.5);
            } else {
                dibujo::color4(cr, p.borde);
                cr.set_line_width(1.0);
            }
            let _ = cr.stroke();
            // Cabecera con degradado.
            cr.save().ok();
            dibujo::redondeado(cr, t.x, t.y, t.w, t.h, 10.0);
            cr.clip();
            let g = cairo::LinearGradient::new(t.x, t.y, t.x + t.w, t.y + CABECERA);
            let (a, b) = if t.vista { (p.turquesa, p.verde) } else { (p.azul, p.acento2) };
            g.add_color_stop_rgba(0.0, a.0, a.1, a.2, 0.95);
            g.add_color_stop_rgba(1.0, b.0, b.1, b.2, 0.95);
            let _ = cr.set_source(&g);
            cr.rectangle(t.x, t.y, t.w, CABECERA);
            let _ = cr.fill();
            cr.restore().ok();
            cr.set_source_rgb(0.12, 0.11, 0.18);
            dibujo::texto_ancho(cr, t.x + 10.0, t.y + 7.0, &format!("{}{}", if t.vista { "◇ " } else { "" }, t.nombre), "Sans Bold 10", t.w - 20.0);
            for (k, (n, tipo, pk, fk)) in t.columnas.iter().take(MAX_COLUMNAS).enumerate() {
                let y = t.y + CABECERA + k as f64 * FILA + 2.0;
                if *pk {
                    dibujo::color(cr, p.amarillo, 1.0);
                    dibujo::texto(cr, t.x + 8.0, y, "●", "Sans 8");
                } else if *fk {
                    dibujo::color(cr, p.acento, 1.0);
                    dibujo::texto(cr, t.x + 8.0, y, "→", "Sans 8");
                }
                dibujo::color(cr, p.texto, 0.95);
                let fuente = if *pk { "Sans Bold 9" } else { "Sans 9" };
                let (nw, _) = dibujo::texto(cr, t.x + 22.0, y, n, fuente);
                dibujo::color4(cr, p.tenue);
                dibujo::texto_ancho(cr, t.x + 30.0 + nw, y + 1.0, tipo, "Sans 8", (t.w - nw - 40.0).max(10.0));
            }
            if t.columnas.len() > MAX_COLUMNAS {
                dibujo::color4(cr, p.tenue);
                dibujo::texto(cr, t.x + 22.0, t.y + CABECERA + MAX_COLUMNAS as f64 * FILA + 2.0, &format!("… {} más", t.columnas.len() - MAX_COLUMNAS), "Sans Italic 8");
            }
            cr.restore().ok();
        }
    }

    fn exportar(self: &Rc<Self>, svg: bool) {
        let Some(app) = self.app.upgrade() else { return };
        let d = gtk::FileDialog::new();
        d.set_title("Exportar el diagrama");
        d.set_initial_name(Some(if svg { "diagrama.svg" } else { "diagrama.png" }));
        let yo = self.clone();
        d.save(Some(&app.ventana), gtk::gio::Cancellable::NONE, move |r| {
            let Ok(f) = r else { return };
            let Some(ruta) = f.path() else { return };
            let p = Paleta::de(&yo.area);
            let (x0, y0, x1, y1) = yo.limites();
            let (w, h) = (x1 - x0 + 80.0, y1 - y0 + 80.0);
            let resultado = (|| -> Result<(), String> {
                if svg {
                    let s = cairo::SvgSurface::new(w, h, Some(&ruta)).map_err(|e| e.to_string())?;
                    let cr = cairo::Context::new(&s).map_err(|e| e.to_string())?;
                    dibujo::fondo_exportacion(&cr, w, h, p.oscuro);
                    cr.translate(40.0 - x0, 40.0 - y0);
                    yo.dibujar(&cr, &p);
                    drop(cr);
                    s.finish();
                    Ok(())
                } else {
                    let escala = 2.0;
                    let s = cairo::ImageSurface::create(cairo::Format::ARgb32, (w * escala) as i32, (h * escala) as i32).map_err(|e| e.to_string())?;
                    let cr = cairo::Context::new(&s).map_err(|e| e.to_string())?;
                    cr.scale(escala, escala);
                    dibujo::fondo_exportacion(&cr, w, h, p.oscuro);
                    cr.translate(40.0 - x0, 40.0 - y0);
                    yo.dibujar(&cr, &p);
                    drop(cr);
                    let mut a = std::fs::File::create(&ruta).map_err(|e| e.to_string())?;
                    s.write_to_png(&mut a).map_err(|e| e.to_string())
                }
            })();
            if let Some(app) = yo.app.upgrade() {
                match resultado {
                    Ok(()) => app.avisos.mostrar(&format!("Diagrama guardado en {}", ruta.display()), TipoAviso::Ok),
                    Err(e) => app.avisos.mostrar(&format!("No se pudo exportar: {e}"), TipoAviso::Error),
                }
            }
        });
    }
}

impl Pestana for PestanaDiagrama {
    fn raiz(&self) -> gtk::Widget {
        self.raiz.clone().upcast()
    }
    fn titulo(&self) -> String {
        let base = self.base.as_ref().filter(|b| !self.c.es_base_de_la_conexion(Some(b)) || self.c.motor() == dbcontroler_motor::Motor::SqlServer);
        match (base, &self.esquema) {
            (Some(b), Some(e)) if b != e => format!("Diagrama · {b}.{e}"),
            (_, Some(e)) => format!("Diagrama · {e}"),
            (Some(b), None) => format!("Diagrama · {b}"),
            (None, None) => format!("Diagrama · {}", self.c.perfil.nombre),
        }
    }
    fn base(&self) -> Option<String> {
        self.base.clone()
    }
    fn icono(&self) -> &'static str {
        "network-workgroup-symbolic"
    }
    fn conexion(&self) -> Option<IdConexion> {
        Some(self.c.id)
    }
    fn como_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capas_por_claves_foraneas() {
        let cat = crate::pruebas::tienda();
        let (mut t, r) = modelo(&cat, None);
        assert!(!t.is_empty());
        assert!(!r.is_empty());
        distribuir(&mut t, &r);
        // Toda hija queda a la derecha de su madre.
        for x in &r {
            if x.hija != x.madre {
                assert!(t[x.hija].x > t[x.madre].x, "{} debería ir tras {}", t[x.hija].nombre, t[x.madre].nombre);
            }
        }
    }

    #[test]
    fn exporta_svg() {
        let cat = crate::pruebas::tienda();
        let (mut t, r) = modelo(&cat, None);
        distribuir(&mut t, &r);
        let d = tempfile::tempdir().expect("temporal");
        let ruta = d.path().join("d.svg");
        let s = cairo::SvgSurface::new(800.0, 600.0, Some(&ruta)).expect("svg");
        let cr = cairo::Context::new(&s).expect("contexto");
        dibujo::fondo_exportacion(&cr, 800.0, 600.0, true);
        drop(cr);
        s.finish();
        assert!(std::fs::read_to_string(&ruta).expect("leer").contains("<svg"));
    }
}
