//! Piezas comunes de la interfaz: etiquetas, botones, tarjetas de cristal,
//! el anillo de progreso, avisos emergentes y diálogos propios.

use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;
use gtk4::{cairo, glib};

/// Etiqueta alineada a la izquierda con las clases indicadas.
pub fn etiqueta(texto: &str, clases: &[&str]) -> gtk::Label {
    let l = gtk::Label::new(Some(texto));
    l.set_xalign(0.0);
    for c in clases.iter().filter(|c| !c.is_empty()) {
        l.add_css_class(c);
    }
    l
}

/// Etiqueta que se ajusta a varias líneas.
pub fn parrafo(texto: &str, clases: &[&str]) -> gtk::Label {
    let l = etiqueta(texto, clases);
    l.set_wrap(true);
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    l
}

pub fn icono(nombre: &str, tamano: i32) -> gtk::Image {
    let i = gtk::Image::from_icon_name(nombre);
    i.set_pixel_size(tamano);
    i
}

pub fn caja(orientacion: gtk::Orientation, espacio: i32) -> gtk::Box {
    gtk::Box::new(orientacion, espacio)
}

pub fn vbox(espacio: i32) -> gtk::Box {
    caja(gtk::Orientation::Vertical, espacio)
}

pub fn hbox(espacio: i32) -> gtk::Box {
    caja(gtk::Orientation::Horizontal, espacio)
}

/// Hueco que se expande.
pub fn relleno() -> gtk::Box {
    let b = hbox(0);
    b.set_hexpand(true);
    b
}

/// Botón con icono y texto.
pub fn boton(texto: &str, icono_nombre: Option<&str>, clase: &str) -> gtk::Button {
    let b = gtk::Button::new();
    let contenido = hbox(8);
    contenido.set_halign(gtk::Align::Center);
    if let Some(i) = icono_nombre {
        contenido.append(&icono(i, 16));
    }
    let l = gtk::Label::new(Some(texto));
    contenido.append(&l);
    b.set_child(Some(&contenido));
    b.add_css_class(clase);
    b
}

/// Botón solo con icono (con su explicación emergente).
pub fn boton_icono(icono_nombre: &str, explicacion: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(icono_nombre);
    b.add_css_class("icono");
    b.set_tooltip_text(Some(explicacion));
    b.set_valign(gtk::Align::Center);
    b
}

/// Caja vertical con aspecto de tarjeta de cristal.
pub fn tarjeta(espacio: i32) -> gtk::Box {
    let t = vbox(espacio);
    t.add_css_class("tarjeta");
    t
}

/// Icono dentro de un cuadrado de cristal.
pub fn insignia(icono_nombre: &str, grande: bool) -> gtk::Box {
    let b = hbox(0);
    b.add_css_class("insignia");
    if grande {
        b.add_css_class("grande");
    }
    let i = gtk::Image::from_icon_name(icono_nombre);
    i.set_hexpand(true);
    i.set_halign(gtk::Align::Center);
    b.append(&i);
    b.set_valign(gtk::Align::Center);
    b.set_halign(gtk::Align::Center);
    // Que el icono centrado no haga crecer a quien lo contiene.
    b.set_hexpand(false);
    b
}

/// Pastilla con texto.
pub fn chip(texto: &str, clase: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(texto));
    l.add_css_class("chip");
    if !clase.is_empty() {
        l.add_css_class(clase);
    }
    l.set_valign(gtk::Align::Center);
    l
}

/// Une un campo con la etiqueta que lo nombra, para que los lectores de
/// pantalla lo anuncien con su nombre.
pub fn rotular(campo: &impl IsA<gtk::Widget>, etiqueta: &gtk::Label) {
    campo.upcast_ref::<gtk::Widget>().update_relation(&[gtk::accessible::Relation::LabelledBy(&[etiqueta.upcast_ref()])]);
}

/// Fila de ajuste: título y descripción a la izquierda, control a la
/// derecha.
pub fn fila_ajuste(titulo: &str, descripcion: &str, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let fila = hbox(16);
    let textos = vbox(2);
    textos.set_hexpand(true);
    textos.set_valign(gtk::Align::Center);
    let nombre = etiqueta(titulo, &[]);
    textos.append(&nombre);
    rotular(control, &nombre);
    if !descripcion.is_empty() {
        let d = parrafo(descripcion, &["dim", "pequeno"]);
        control.upcast_ref::<gtk::Widget>().update_relation(&[gtk::accessible::Relation::DescribedBy(&[d.upcast_ref()])]);
        textos.append(&d);
    }
    fila.append(&textos);
    control.set_valign(gtk::Align::Center);
    fila.append(control);
    fila
}

/// Estado vacío con icono, título, texto y (opcionalmente) un botón.
pub fn vacio(icono_nombre: &str, titulo: &str, texto: &str, accion: Option<&gtk::Button>) -> gtk::Box {
    let b = vbox(10);
    b.add_css_class("vacio");
    b.set_valign(gtk::Align::Center);
    b.set_halign(gtk::Align::Center);
    b.set_vexpand(true);
    b.set_margin_top(30);
    b.set_margin_bottom(30);
    let i = gtk::Image::from_icon_name(icono_nombre);
    b.append(&i);
    let t = gtk::Label::new(Some(titulo));
    t.add_css_class("grande");
    b.append(&t);
    let p = gtk::Label::new(Some(texto));
    p.add_css_class("dim");
    p.set_wrap(true);
    p.set_justify(gtk::Justification::Center);
    p.set_max_width_chars(60);
    b.append(&p);
    if let Some(a) = accion {
        a.set_halign(gtk::Align::Center);
        a.set_margin_top(8);
        b.append(a);
    }
    b
}

/// Caja de mensaje coloreada (`caja-info`, `caja-error`, `caja-ok`,
/// `aviso-importante`).
pub fn caja_mensaje(clase: &str, icono_nombre: &str, texto: &str) -> gtk::Box {
    let b = hbox(12);
    b.add_css_class(clase);
    let i = icono(icono_nombre, 20);
    i.set_valign(gtk::Align::Start);
    b.append(&i);
    let l = parrafo(texto, &[]);
    l.set_hexpand(true);
    b.append(&l);
    b
}

/// Ventana con desplazamiento vertical.
pub fn desplazable(hijo: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let s = gtk::ScrolledWindow::new();
    s.set_hscrollbar_policy(gtk::PolicyType::Never);
    s.set_vexpand(true);
    s.set_child(Some(hijo));
    s
}

/// Barra de herramientas que se desplaza en horizontal si la ventana es
/// estrecha (en vez de obligar a la ventana a ensancharse).
pub fn barra_desplazable(barra: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let s = gtk::ScrolledWindow::new();
    s.set_hscrollbar_policy(gtk::PolicyType::Automatic);
    s.set_vscrollbar_policy(gtk::PolicyType::Never);
    s.set_propagate_natural_width(true);
    s.set_propagate_natural_height(true);
    s.set_child(Some(barra));
    s
}

/// Quita todos los hijos de una caja.
pub fn vaciar(caja: &gtk::Box) {
    while let Some(h) = caja.first_child() {
        caja.remove(&h);
    }
}

/// Título y subtítulo de una pantalla, con controles a la derecha.
pub fn cabecera(titulo: &str, subtitulo: &str) -> (gtk::Box, gtk::Label, gtk::Box) {
    let fila = hbox(12);
    let textos = vbox(2);
    textos.set_hexpand(true);
    textos.append(&etiqueta(titulo, &["titulo-pantalla"]));
    let sub = etiqueta(subtitulo, &["subtitulo"]);
    sub.set_wrap(true);
    textos.append(&sub);
    fila.append(&textos);
    let acciones = hbox(8);
    acciones.set_valign(gtk::Align::Center);
    fila.append(&acciones);
    (fila, sub, acciones)
}

/// Lista desplegable de textos.
pub fn desplegable(opciones: &[&str], elegida: u32) -> gtk::DropDown {
    let d = gtk::DropDown::from_strings(opciones);
    d.set_selected(elegida);
    d
}

/// Botón de opción (tarjeta seleccionable con icono, título y texto).
pub fn opcion(icono_nombre: &str, titulo: &str, texto: &str) -> gtk::ToggleButton {
    let b = gtk::ToggleButton::new();
    b.add_css_class("opcion");
    let fila = hbox(12);
    fila.append(&insignia(icono_nombre, false));
    let textos = vbox(2);
    textos.set_valign(gtk::Align::Center);
    textos.append(&etiqueta(titulo, &["titulo-tarjeta"]));
    if !texto.is_empty() {
        let p = parrafo(texto, &["dim", "pequeno"]);
        p.set_max_width_chars(34);
        textos.append(&p);
    }
    fila.append(&textos);
    b.set_child(Some(&fila));
    b
}

// --------------------------------------------------------------------------
// Anillo de progreso
// --------------------------------------------------------------------------

/// Anillo de progreso dibujado con cairo, con el porcentaje en el centro.
/// Sin fracción conocida gira un arco (indeterminado).
#[derive(Clone)]
pub struct Anillo {
    pub widget: gtk::Overlay,
    area: gtk::DrawingArea,
    texto: gtk::Label,
    fraccion: Rc<Cell<Option<f64>>>,
    giro: Rc<Cell<f64>>,
    tic: Rc<RefCell<Option<gtk::TickCallbackId>>>,
}

impl Anillo {
    pub fn new(tamano: i32) -> Self {
        let area = gtk::DrawingArea::new();
        area.set_content_width(tamano);
        area.set_content_height(tamano);
        let fraccion: Rc<Cell<Option<f64>>> = Rc::new(Cell::new(None));
        let giro = Rc::new(Cell::new(0.0));
        let f2 = fraccion.clone();
        let g2 = giro.clone();
        area.set_draw_func(move |_, cr, w, h| {
            dibujar_anillo(cr, f64::from(w), f64::from(h), f2.get(), g2.get());
        });
        let texto = gtk::Label::new(None);
        texto.add_css_class("anillo-texto");
        texto.add_css_class("numero");
        let widget = gtk::Overlay::new();
        widget.set_child(Some(&area));
        widget.add_overlay(&texto);
        widget.set_valign(gtk::Align::Center);
        let a = Anillo { widget, area, texto, fraccion, giro, tic: Rc::new(RefCell::new(None)) };
        a.set_fraccion(None);
        a
    }

    /// Fija la fracción (0 a 1) o `None` para el modo indeterminado.
    pub fn set_fraccion(&self, f: Option<f64>) {
        let f = f.map(|x| x.clamp(0.0, 1.0));
        self.fraccion.set(f);
        match f {
            Some(x) => {
                self.texto.set_text(&format!("{:.0} %", x * 100.0));
                if let Some(id) = self.tic.borrow_mut().take() {
                    id.remove();
                }
            }
            None => {
                self.texto.set_text("");
                if self.tic.borrow().is_none() {
                    let giro = self.giro.clone();
                    let id = self.area.add_tick_callback(move |a, reloj| {
                        let t = reloj.frame_time() as f64 / 1_000_000.0;
                        giro.set((t * 1.4) % (2.0 * PI));
                        a.queue_draw();
                        glib::ControlFlow::Continue
                    });
                    *self.tic.borrow_mut() = Some(id);
                }
            }
        }
        self.area.queue_draw();
    }

    /// Detiene la animación y marca el final (lleno o vacío).
    pub fn terminar(&self, bien: bool) {
        if let Some(id) = self.tic.borrow_mut().take() {
            id.remove();
        }
        self.fraccion.set(Some(if bien { 1.0 } else { 0.0 }));
        self.texto.set_text(if bien { "✓" } else { "✕" });
        self.area.queue_draw();
    }
}

fn dibujar_anillo(cr: &cairo::Context, w: f64, h: f64, fraccion: Option<f64>, giro: f64) {
    let grosor = (w.min(h) * 0.11).max(3.0);
    let r = w.min(h) / 2.0 - grosor;
    let (cx, cy) = (w / 2.0, h / 2.0);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_width(grosor);
    // Pista.
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.12);
    cr.arc(cx, cy, r, 0.0, 2.0 * PI);
    let _ = cr.stroke();
    let degradado = cairo::LinearGradient::new(0.0, 0.0, w, h);
    degradado.add_color_stop_rgba(0.0, 0.537, 0.706, 0.980, 1.0); // blue
    degradado.add_color_stop_rgba(0.6, 0.706, 0.745, 0.996, 1.0); // lavender
    degradado.add_color_stop_rgba(1.0, 0.796, 0.651, 0.969, 1.0); // mauve
    let _ = cr.set_source(&degradado);
    let inicio = -PI / 2.0;
    match fraccion {
        Some(f) if f > 0.0 => {
            cr.arc(cx, cy, r, inicio, inicio + 2.0 * PI * f);
            let _ = cr.stroke();
        }
        Some(_) => {}
        None => {
            cr.arc(cx, cy, r, inicio + giro, inicio + giro + PI * 0.6);
            let _ = cr.stroke();
        }
    }
}

// --------------------------------------------------------------------------
// Avisos emergentes
// --------------------------------------------------------------------------

/// Clase de aviso.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipoAviso {
    Info,
    Ok,
    Error,
}

/// Aviso emergente en la parte superior de la ventana. Muestra uno cada
/// vez; los que llegan mientras hay otro a la vista esperan en una cola,
/// para que un error no quede tapado al instante por el aviso siguiente.
pub struct Avisos {
    pub widget: gtk::Revealer,
    estado: Rc<EstadoAvisos>,
}

struct EstadoAvisos {
    widget: gtk::Revealer,
    caja: gtk::Box,
    icono: gtk::Image,
    texto: gtk::Label,
    temporizador: RefCell<Option<glib::SourceId>>,
    cola: RefCell<std::collections::VecDeque<(String, TipoAviso)>>,
    /// Texto y tipo del aviso a la vista, si lo hay.
    actual: RefCell<Option<(String, TipoAviso)>>,
}

impl EstadoAvisos {
    fn poner(self: &Rc<Self>, texto: &str, tipo: TipoAviso) {
        self.caja.remove_css_class("ok");
        self.caja.remove_css_class("error");
        let icono = match tipo {
            TipoAviso::Info => "dialog-information-symbolic",
            TipoAviso::Ok => {
                self.caja.add_css_class("ok");
                "object-select-symbolic"
            }
            TipoAviso::Error => {
                self.caja.add_css_class("error");
                "dialog-warning-symbolic"
            }
        };
        self.icono.set_icon_name(Some(icono));
        self.texto.set_text(texto);
        *self.actual.borrow_mut() = Some((texto.to_string(), tipo));
        self.widget.set_reveal_child(true);
        if let Some(id) = self.temporizador.borrow_mut().take() {
            id.remove();
        }
        let yo = Rc::downgrade(self);
        let segundos = if tipo == TipoAviso::Error { 8 } else { 5 };
        let id = glib::timeout_add_seconds_local_once(segundos, move || {
            if let Some(e) = yo.upgrade() {
                e.temporizador.borrow_mut().take();
                e.quitar();
            }
        });
        *self.temporizador.borrow_mut() = Some(id);
    }

    /// Oculta el aviso actual y, si hay más en cola, enseña el siguiente.
    fn quitar(self: &Rc<Self>) {
        if let Some(id) = self.temporizador.borrow_mut().take() {
            id.remove();
        }
        self.actual.borrow_mut().take();
        let siguiente = self.cola.borrow_mut().pop_front();
        match siguiente {
            Some((t, tipo)) => self.poner(&t, tipo),
            None => self.widget.set_reveal_child(false),
        }
    }

    fn mostrar(self: &Rc<Self>, texto: &str, tipo: TipoAviso) {
        let ocupado = self.actual.borrow().clone();
        match ocupado {
            None => self.poner(texto, tipo),
            Some((t, _)) if t == texto => {}
            // Un aviso informativo o de éxito no hace esperar a nadie: se
            // sustituye. Un error se queda a la vista hasta que vence.
            Some((_, TipoAviso::Ok | TipoAviso::Info)) if self.cola.borrow().is_empty() => {
                if tipo == TipoAviso::Error {
                    self.poner(texto, tipo);
                } else {
                    self.cola.borrow_mut().push_back((texto.to_string(), tipo));
                    self.quitar();
                }
            }
            Some(_) => {
                let mut cola = self.cola.borrow_mut();
                if !cola.iter().any(|(t, _)| t == texto) {
                    cola.push_back((texto.to_string(), tipo));
                }
            }
        }
    }
}

impl Avisos {
    pub fn new() -> Self {
        let caja = hbox(10);
        caja.add_css_class("toast");
        let icono = icono("dialog-information-symbolic", 16);
        caja.append(&icono);
        let texto = gtk::Label::new(None);
        texto.set_wrap(true);
        texto.set_max_width_chars(70);
        caja.append(&texto);
        let cerrar = gtk::Button::from_icon_name("window-close-symbolic");
        cerrar.add_css_class("plano");
        cerrar.add_css_class("pequeno");
        cerrar.set_tooltip_text(Some("Cerrar el aviso"));
        cerrar.update_property(&[gtk::accessible::Property::Label("Cerrar el aviso")]);
        caja.append(&cerrar);
        let widget = gtk::Revealer::new();
        widget.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        widget.set_transition_duration(260);
        widget.set_child(Some(&caja));
        widget.set_halign(gtk::Align::Center);
        widget.set_valign(gtk::Align::Start);
        widget.set_can_target(true);
        let estado = Rc::new(EstadoAvisos {
            widget: widget.clone(),
            caja,
            icono,
            texto,
            temporizador: RefCell::new(None),
            cola: RefCell::new(std::collections::VecDeque::new()),
            actual: RefCell::new(None),
        });
        let e2 = Rc::downgrade(&estado);
        cerrar.connect_clicked(move |_| {
            if let Some(e) = e2.upgrade() {
                e.quitar();
            }
        });
        Avisos { widget, estado }
    }

    pub fn mostrar(&self, texto: &str, tipo: TipoAviso) {
        self.estado.mostrar(texto, tipo);
    }

}

impl Default for Avisos {
    fn default() -> Self {
        Self::new()
    }
}

// --------------------------------------------------------------------------
// Diálogos
// --------------------------------------------------------------------------

/// Botón que recibe el foco y es el predeterminado (el que pulsa Intro):
/// si hay una acción peligrosa, el primer botón que no lo es («Cancelar»),
/// para que una pulsación de Intro o Espacio no borre nada; si no, el
/// principal.
fn boton_por_defecto(botones: &[(&str, &str)]) -> Option<usize> {
    if botones.iter().any(|(_, c)| *c == "peligro") {
        botones.iter().position(|(_, c)| *c != "peligro" && *c != "principal")
    } else {
        botones.iter().position(|(_, c)| *c == "principal")
    }
}

/// Ventana modal de cristal con título, cuerpo y botones. `responder`
/// recibe el índice del botón pulsado (o `None` si se cerró con Escape o la
/// ventana) y devuelve si hay que cerrar. El botón predeterminado lo elige
/// [`boton_por_defecto`].
pub fn dialogo(
    padre: &gtk::Window,
    titulo: &str,
    cuerpo: &impl IsA<gtk::Widget>,
    botones: &[(&str, &str)],
    responder: impl Fn(Option<usize>, &gtk::Window) -> bool + 'static,
) -> gtk::Window {
    dialogo_con_foco(padre, titulo, cuerpo, botones, boton_por_defecto(botones), responder)
}

/// Como [`dialogo`], indicando qué botón (por índice) es el predeterminado
/// y recibe el foco; `None` para ninguno.
pub fn dialogo_con_foco(
    padre: &gtk::Window,
    titulo: &str,
    cuerpo: &impl IsA<gtk::Widget>,
    botones: &[(&str, &str)],
    foco: Option<usize>,
    responder: impl Fn(Option<usize>, &gtk::Window) -> bool + 'static,
) -> gtk::Window {
    construir_dialogo(padre, titulo, cuerpo.upcast_ref(), None, botones, foco, responder)
}

/// Como [`dialogo`] sin botones propios y con un pie fijo (fuera de la
/// parte que se desplaza): los botones de un asistente siempre a la vista.
pub fn dialogo_con_pie(
    padre: &gtk::Window,
    titulo: &str,
    cuerpo: &impl IsA<gtk::Widget>,
    pie: &impl IsA<gtk::Widget>,
    responder: impl Fn(Option<usize>, &gtk::Window) -> bool + 'static,
) -> gtk::Window {
    construir_dialogo(padre, titulo, cuerpo.upcast_ref(), Some(pie.upcast_ref()), &[], None, responder)
}

fn construir_dialogo(
    padre: &gtk::Window,
    titulo: &str,
    cuerpo: &gtk::Widget,
    pie: Option<&gtk::Widget>,
    botones: &[(&str, &str)],
    foco: Option<usize>,
    responder: impl Fn(Option<usize>, &gtk::Window) -> bool + 'static,
) -> gtk::Window {
    let v = gtk::Window::builder()
        .transient_for(padre)
        .modal(true)
        .title(titulo)
        .build();
    v.add_css_class("dialogo-cristal");
    for c in ["oscuro", "claro"] {
        if padre.has_css_class(c) {
            v.add_css_class(c);
        }
    }
    let barra = gtk::WindowHandle::new();
    let fila = hbox(10);
    fila.set_margin_top(14);
    fila.set_margin_start(22);
    fila.set_margin_end(14);
    let t = etiqueta(titulo, &["titulo-dialogo"]);
    t.set_hexpand(true);
    fila.append(&t);
    barra.set_child(Some(&fila));
    v.set_titlebar(Some(&barra));

    let contenido = vbox(18);
    contenido.add_css_class("cuerpo");
    // El cuerpo se desplaza si no cabe en la pantalla.
    let desplazable = gtk::ScrolledWindow::new();
    desplazable.set_hscrollbar_policy(gtk::PolicyType::Never);
    desplazable.set_propagate_natural_height(true);
    desplazable.set_propagate_natural_width(true);
    desplazable.set_max_content_height(560);
    desplazable.set_child(Some(cuerpo));
    contenido.append(&desplazable);
    if let Some(pie) = pie {
        // Un asistente cambia de página sin que la ventana crezca: altura
        // fija suficiente para cualquiera de sus pasos.
        desplazable.set_min_content_height(440);
        contenido.append(pie);
    }
    let responder = Rc::new(responder);
    if !botones.is_empty() {
        let fila_botones = hbox(10);
        fila_botones.set_halign(gtk::Align::End);
        for (i, (texto, clase)) in botones.iter().enumerate() {
            let b = boton(texto, None, clase);
            let r = responder.clone();
            let v2 = v.clone();
            b.connect_clicked(move |_| {
                if r(Some(i), &v2) {
                    v2.close();
                }
            });
            fila_botones.append(&b);
            if foco == Some(i) {
                v.set_default_widget(Some(&b));
                // Que el foco no caiga en un texto seleccionable.
                gtk::prelude::GtkWindowExt::set_focus(&v, Some(&b));
            }
        }
        contenido.append(&fila_botones);
    }
    v.set_child(Some(&contenido));

    let teclas = gtk::EventControllerKey::new();
    let v2 = v.clone();
    let r = responder.clone();
    teclas.connect_key_pressed(move |_, tecla, _, _| {
        if tecla == gtk::gdk::Key::Escape {
            if r(None, &v2) {
                v2.close();
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    v.add_controller(teclas);
    v.present();
    if let Some(b) = v.default_widget() {
        glib::idle_add_local_once(move || {
            b.grab_focus();
        });
    }
    v
}

/// Pregunta de confirmación. `si` se llama solo si se acepta.
pub fn confirmar(
    padre: &gtk::Window,
    titulo: &str,
    texto: &str,
    aceptar: &str,
    peligroso: bool,
    si: impl Fn() + 'static,
) {
    let cuerpo = parrafo(texto, &[]);
    cuerpo.set_max_width_chars(56);
    let clase = if peligroso { "peligro" } else { "principal" };
    dialogo(padre, titulo, &cuerpo, &[("Cancelar", "cristal"), (aceptar, clase)], move |r, _| {
        if r == Some(1) {
            si();
        }
        true
    });
}

/// Mensaje con un solo botón.
pub fn informar(padre: &gtk::Window, titulo: &str, texto: &str) {
    let cuerpo = parrafo(texto, &[]);
    cuerpo.set_max_width_chars(60);
    cuerpo.set_selectable(true);
    dialogo(padre, titulo, &cuerpo, &[("Aceptar", "principal")], |_, _| true);
}

// --------------------------------------------------------------------------
// Piezas propias de DBcontroler
// --------------------------------------------------------------------------

/// Barra fina del color de un entorno o de una conexión.
pub fn franja(color: Option<&str>, alto: i32) -> gtk::DrawingArea {
    let a = gtk::DrawingArea::new();
    a.set_content_height(alto);
    a.set_hexpand(true);
    let c = color.map(crate::estilo::hex);
    a.set_draw_func(move |_, cr, w, h| {
        let Some((r, g, b)) = c else { return };
        let grad = cairo::LinearGradient::new(0.0, 0.0, f64::from(w), 0.0);
        grad.add_color_stop_rgba(0.0, r, g, b, 0.95);
        grad.add_color_stop_rgba(1.0, r, g, b, 0.35);
        let _ = cr.set_source(&grad);
        cr.rectangle(0.0, 0.0, f64::from(w), f64::from(h));
        let _ = cr.fill();
    });
    a
}

/// Chip con el entorno de una conexión (verde, amarillo o rojo).
pub fn chip_entorno(entorno: dbcontroler_motor::perfil::Entorno) -> gtk::Label {
    use dbcontroler_motor::perfil::Entorno;
    let clase = match entorno {
        Entorno::Desarrollo => "desarrollo",
        Entorno::Pruebas => "pruebas",
        Entorno::Produccion => "produccion",
        Entorno::Ninguno => "gris",
    };
    chip(entorno.nombre(), clase)
}

/// Etiqueta encima de un campo de formulario.
pub fn campo(titulo: &str, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let b = vbox(4);
    let l = etiqueta(titulo, &["dim", "pequeno"]);
    b.append(&l);
    b.append(control);
    rotular(control, &l);
    b
}

/// Campo de texto con un texto de ayuda.
pub fn entrada(texto: &str, ayuda: &str) -> gtk::Entry {
    let e = gtk::Entry::new();
    e.set_text(texto);
    e.set_placeholder_text(Some(ayuda));
    e
}

/// Rueda de espera.
pub fn rueda() -> gtk::Spinner {
    let s = gtk::Spinner::new();
    s.set_spinning(true);
    s
}

/// Popover de cristal con una lista de acciones (texto, icono, acción).
/// Las acciones con texto que empieza por «!» se muestran en rojo.
pub fn popover_acciones(acciones: Vec<(String, &'static str, Rc<dyn Fn()>)>) -> gtk::Popover {
    let p = gtk::Popover::new();
    p.set_has_arrow(false);
    let caja = vbox(1);
    for (texto, icono_nombre, f) in acciones {
        if texto == "-" {
            caja.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            continue;
        }
        let (texto, peligro) = match texto.strip_prefix('!') {
            Some(t) => (t.to_string(), true),
            None => (texto, false),
        };
        let b = boton(&texto, if icono_nombre.is_empty() { None } else { Some(icono_nombre) }, "plano");
        if let Some(c) = b.child() {
            c.set_halign(gtk::Align::Start);
        }
        if peligro {
            b.add_css_class("error-texto");
        }
        let p2 = p.clone();
        b.connect_clicked(move |_| {
            p2.popdown();
            f();
        });
        caja.append(&b);
    }
    p.set_child(Some(&caja));
    p
}

/// Botón con menú de acciones.
pub fn boton_menu(icono_nombre: &str, texto: Option<&str>, explicacion: &str, acciones: Vec<(String, &'static str, Rc<dyn Fn()>)>) -> gtk::MenuButton {
    let m = gtk::MenuButton::new();
    match texto {
        Some(t) => {
            let c = hbox(6);
            c.append(&icono(icono_nombre, 16));
            c.append(&gtk::Label::new(Some(t)));
            m.set_child(Some(&c));
        }
        None => m.set_icon_name(icono_nombre),
    }
    m.add_css_class("icono");
    m.set_tooltip_text(Some(explicacion));
    m.set_popover(Some(&popover_acciones(acciones)));
    m
}

/// Muestra un menú de acciones en una posición de un widget.
pub fn menu_en(padre: &impl IsA<gtk::Widget>, x: f64, y: f64, acciones: Vec<(String, &'static str, Rc<dyn Fn()>)>) {
    let p = popover_acciones(acciones);
    p.set_parent(padre);
    p.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    p.set_position(gtk::PositionType::Bottom);
    p.connect_closed(|p| {
        let p = p.clone();
        glib::idle_add_local_once(move || p.unparent());
    });
    p.popup();
}

/// Pide un texto en un diálogo de cristal. `f` recibe el texto si se acepta.
pub fn pedir_texto(padre: &gtk::Window, titulo: &str, explicacion: &str, valor: &str, aceptar: &str, f: impl Fn(String) + 'static) {
    let cuerpo = vbox(12);
    if !explicacion.is_empty() {
        let p = parrafo(explicacion, &[]);
        p.set_max_width_chars(56);
        cuerpo.append(&p);
    }
    let e = gtk::Entry::new();
    e.set_text(valor);
    e.set_activates_default(true);
    cuerpo.append(&e);
    let e2 = e.clone();
    dialogo(padre, titulo, &cuerpo, &[("Cancelar", "cristal"), (aceptar, "principal")], move |r, _| {
        if r == Some(1) {
            let t = e2.text().trim().to_string();
            if t.is_empty() {
                e2.add_css_class("error");
                return false;
            }
            f(t);
        }
        true
    });
    glib::idle_add_local_once(move || {
        e.grab_focus();
    });
}

/// Tabla de solo lectura con textos (estructura, índices, sesiones…).
/// Cada fila es un vector con tantos textos como cabeceras.
pub fn tabla_textos(cabeceras: &[&str], filas: Vec<Vec<String>>) -> gtk::ScrolledWindow {
    let almacen = gtk::gio::ListStore::new::<glib::BoxedAnyObject>();
    for f in filas {
        almacen.append(&glib::BoxedAnyObject::new(f));
    }
    let seleccion = gtk::SingleSelection::new(Some(almacen.clone()));
    let vista = gtk::ColumnView::new(Some(seleccion));
    vista.add_css_class("cristal");
    vista.add_css_class("cuadricula");
    vista.set_reorderable(false);
    vista.set_show_column_separators(false);
    // Anchura de cada columna según su contenido (como mucho 40 caracteres).
    let anchos: Vec<u32> = (0..cabeceras.len())
        .map(|i| {
            let mut m = cabeceras[i].chars().count();
            for k in 0..almacen.n_items().min(500) {
                if let Some(o) = almacen.item(k).and_downcast::<glib::BoxedAnyObject>() {
                    m = m.max(o.borrow::<Vec<String>>().get(i).map(|t| t.chars().count()).unwrap_or(0));
                }
            }
            m.clamp(3, 40) as u32
        })
        .collect();
    for (i, c) in cabeceras.iter().enumerate() {
        let fabrica = gtk::SignalListItemFactory::new();
        let ancho = anchos[i];
        fabrica.connect_setup(move |_, o| {
            let Some(li) = o.downcast_ref::<gtk::ListItem>() else { return };
            let l = gtk::Inscription::new(None);
            l.set_min_chars(ancho.min(12));
            l.set_nat_chars(ancho);
            l.set_hexpand(true);
            li.set_child(Some(&l));
        });
        fabrica.connect_bind(move |_, o| {
            let Some(li) = o.downcast_ref::<gtk::ListItem>() else { return };
            let (Some(l), Some(obj)) = (li.child().and_downcast::<gtk::Inscription>(), li.item().and_downcast::<glib::BoxedAnyObject>()) else {
                return;
            };
            let fila = obj.borrow::<Vec<String>>();
            let t = fila.get(i).cloned().unwrap_or_default();
            l.set_tooltip_text(if t.chars().count() > 40 { Some(t.as_str()) } else { None });
            l.set_text(Some(&t));
        });
        let col = gtk::ColumnViewColumn::new(Some(c), Some(fabrica));
        col.set_resizable(true);
        col.set_expand(i + 1 == cabeceras.len());
        vista.append_column(&col);
    }
    let s = gtk::ScrolledWindow::new();
    s.set_child(Some(&vista));
    s.set_vexpand(true);
    s.set_hexpand(true);
    s
}

/// Copia un texto al portapapeles.
pub fn copiar(widget: &impl IsA<gtk::Widget>, texto: &str) {
    widget.upcast_ref::<gtk::Widget>().clipboard().set_text(texto);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_boton_peligroso_nunca_es_el_predeterminado() {
        assert_eq!(boton_por_defecto(&[("Cancelar", "cristal"), ("Eliminar", "peligro")]), Some(0));
        assert_eq!(boton_por_defecto(&[("Cancelar", "cristal"), ("Guardar", "principal")]), Some(1));
        assert_eq!(boton_por_defecto(&[("Aceptar", "principal")]), Some(0));
        assert_eq!(boton_por_defecto(&[("Borrar", "peligro")]), None);
        assert_eq!(boton_por_defecto(&[]), None);
    }
}
