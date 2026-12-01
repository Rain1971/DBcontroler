//! Editor SQL: GtkSourceView 5 (característica `sourceview`) o un
//! GtkTextView con resaltado propio hecho con el tokenizador del asistente.
//!
//! Encima del campo de texto se añaden:
//!
//! * Autocompletado del asistente (`completado::completar`) en una ventana
//!   emergente de cristal con la documentación de cada sugerencia. Se abre
//!   solo al escribir (tras 120 ms) o con Ctrl+Espacio.
//! * Plantillas: escribir el atajo (`sel`, `ins`…) y pulsar Tab.
//! * Avisos en línea: la validación corre en otro hilo 300 ms después de
//!   dejar de escribir y subraya los fragmentos con problemas; al pasar el
//!   ratón se ve el mensaje y la ayuda.
//! * Resaltado de un fragmento (pasos de la explicación) y de la sentencia
//!   que ha fallado.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use dbcontroler_motor::Dialecto;
use dbcontroler_motor::sql::completado::{self, OpcionesCompletado, Sugerencia, TipoSugerencia};
use dbcontroler_motor::sql::lexico::{self, ClaseToken};
use dbcontroler_motor::sql::validacion::{self, CodigoDiagnostico, Diagnostico, OpcionesValidacion, Severidad};
use dbcontroler_motor::sql::{Catalogo, plantillas};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::acciones;
use crate::formato::{byte_a_caracter, caracter_a_byte, escapar};
use crate::preferencias::TemaEfectivo;
use crate::widgets;

thread_local! {
    static EDITORES: RefCell<Vec<Weak<EditorSql>>> = const { RefCell::new(Vec::new()) };
    static TEMA: Cell<TemaEfectivo> = const { Cell::new(TemaEfectivo::Oscuro) };
}

/// Cambia el esquema de colores de todos los editores abiertos.
pub fn cambiar_esquema_todos(t: TemaEfectivo) {
    TEMA.with(|x| x.set(t));
    EDITORES.with(|e| {
        e.borrow_mut().retain(|w| w.strong_count() > 0);
        for ed in e.borrow().iter().filter_map(Weak::upgrade) {
            ed.aplicar_tema(t);
        }
    });
}

/// Ventana emergente del autocompletado.
struct Emergente {
    popover: gtk::Popover,
    lista: gtk::ListBox,
    contexto: gtk::Label,
    doc: gtk::Label,
    sugerencias: RefCell<Vec<Sugerencia>>,
    reemplazar: RefCell<Range<usize>>,
}

/// Editor SQL con sus ayudas.
pub struct EditorSql {
    pub raiz: gtk::ScrolledWindow,
    pub vista: gtk::TextView,
    pub buffer: gtk::TextBuffer,
    dialecto: Cell<Dialecto>,
    catalogo: RefCell<Arc<Catalogo>>,
    pub opciones_validacion: RefCell<OpcionesValidacion>,
    pub autocompletado_auto: Cell<bool>,
    pub alias_automaticos: Cell<bool>,
    pub mayusculas: Cell<bool>,
    pub atajos: RefCell<std::collections::BTreeMap<String, String>>,
    diagnosticos: RefCell<Vec<Diagnostico>>,
    generacion: Cell<u64>,
    /// Rango de un aviso que se calló porque se estaba escribiendo esa
    /// palabra: al salir el cursor de él, se vuelve a validar.
    callado: RefCell<Option<Range<usize>>>,
    emergente: Emergente,
    t_resaltado: RefCell<Option<glib::SourceId>>,
    t_validacion: RefCell<Option<glib::SourceId>>,
    t_completado: RefCell<Option<glib::SourceId>>,
    disparar: Cell<bool>,
    /// Acción del editor pulsada con su atajo (nombre de `acciones`), o
    /// «escape». Devuelve si se ha atendido.
    pub al_accion: RefCell<Option<Rc<dyn Fn(&str) -> bool>>>,
    /// Diagnósticos nuevos.
    pub al_diagnosticar: RefCell<Option<Rc<dyn Fn(&[Diagnostico])>>>,
    /// Texto cambiado.
    pub al_cambiar: RefCell<Option<Rc<dyn Fn()>>>,
    /// Cursor movido: (línea, columna) desde 1.
    pub al_mover: RefCell<Option<Rc<dyn Fn(i32, i32)>>>,
    propio: bool,
}

impl EditorSql {
    pub fn new(dialecto: Dialecto) -> Rc<EditorSql> {
        let (vista, buffer, propio) = crear_vista();
        vista.add_css_class("editor");
        vista.set_monospace(true);
        vista.set_wrap_mode(gtk::WrapMode::None);
        vista.set_left_margin(6);
        vista.set_top_margin(6);
        vista.set_bottom_margin(40);
        vista.set_has_tooltip(true);
        let raiz = gtk::ScrolledWindow::new();
        raiz.set_child(Some(&vista));
        raiz.set_vexpand(true);
        raiz.set_hexpand(true);

        crear_etiquetas(&buffer);

        let emergente = crear_emergente(&vista);
        let ed = Rc::new(EditorSql {
            raiz,
            vista,
            buffer,
            dialecto: Cell::new(dialecto),
            catalogo: RefCell::new(Arc::new(Catalogo::vacio(dialecto))),
            opciones_validacion: RefCell::new(OpcionesValidacion::default()),
            autocompletado_auto: Cell::new(true),
            alias_automaticos: Cell::new(true),
            mayusculas: Cell::new(true),
            atajos: RefCell::new(Default::default()),
            diagnosticos: RefCell::new(Vec::new()),
            generacion: Cell::new(0),
            callado: RefCell::new(None),
            emergente,
            t_resaltado: RefCell::new(None),
            t_validacion: RefCell::new(None),
            t_completado: RefCell::new(None),
            disparar: Cell::new(false),
            al_accion: RefCell::new(None),
            al_diagnosticar: RefCell::new(None),
            al_cambiar: RefCell::new(None),
            al_mover: RefCell::new(None),
            propio,
        });
        ed.conectar();
        ed.aplicar_tema(TEMA.with(|t| t.get()));
        EDITORES.with(|e| e.borrow_mut().push(Rc::downgrade(&ed)));
        ed
    }

    fn conectar(self: &Rc<Self>) {
        // Teclas: antes que el propio campo de texto.
        let teclas = gtk::EventControllerKey::new();
        teclas.set_propagation_phase(gtk::PropagationPhase::Capture);
        let yo = Rc::downgrade(self);
        teclas.connect_key_pressed(move |_, tecla, _, m| {
            let Some(ed) = yo.upgrade() else { return glib::Propagation::Proceed };
            ed.tecla(tecla, m)
        });
        self.vista.add_controller(teclas);

        let yo = Rc::downgrade(self);
        self.buffer.connect_insert_text(move |_, _, texto| {
            if let Some(ed) = yo.upgrade() {
                let c = texto.chars().last();
                ed.disparar.set(texto.chars().count() == 1 && c.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.'));
            }
        });
        let yo = Rc::downgrade(self);
        self.buffer.connect_changed(move |_| {
            if let Some(ed) = yo.upgrade() {
                ed.al_cambiar_texto();
            }
        });
        let yo = Rc::downgrade(self);
        self.buffer.connect_mark_set(move |b, it, marca| {
            if marca.name().as_deref() != Some("insert") {
                return;
            }
            let Some(ed) = yo.upgrade() else { return };
            let _ = b;
            let fuera = ed.callado.borrow().as_ref().is_some_and(|r| {
                let c = ed.cursor();
                c < r.start || c > r.end
            });
            if fuera {
                ed.callado.borrow_mut().take();
                ed.validar();
            }
            if let Some(f) = ed.al_mover.borrow().clone() {
                f(it.line() + 1, it.line_offset() + 1);
            }
        });
        let yo = Rc::downgrade(self);
        self.vista.connect_query_tooltip(move |v, x, y, teclado, tip| {
            let Some(ed) = yo.upgrade() else { return false };
            if teclado {
                return false;
            }
            let (bx, by) = v.window_to_buffer_coords(gtk::TextWindowType::Widget, x, y);
            let Some(it) = v.iter_at_location(bx, by) else { return false };
            let texto = ed.texto();
            let byte = caracter_a_byte(&texto, it.offset() as usize);
            let diags = ed.diagnosticos.borrow();
            let Some(d) = diags.iter().filter(|d| d.rango.start <= byte && byte <= d.rango.end).max_by_key(|d| d.severidad) else {
                return false;
            };
            let mut m = format!("<b>{}</b>", escapar(&d.mensaje));
            if let Some(a) = &d.ayuda {
                m.push_str(&format!("\n{}", escapar(a)));
            }
            for a in &d.arreglos {
                m.push_str(&format!("\n💡 {}", escapar(&a.titulo)));
            }
            tip.set_markup(Some(&m));
            true
        });
        // Al perder el foco se cierra el autocompletado.
        let foco = gtk::EventControllerFocus::new();
        let yo = Rc::downgrade(self);
        foco.connect_leave(move |_| {
            if let Some(ed) = yo.upgrade() {
                let e2 = ed.clone();
                glib::timeout_add_local_once(Duration::from_millis(150), move || {
                    if !e2.vista.has_focus() {
                        e2.emergente.popover.popdown();
                    }
                });
            }
        });
        self.vista.add_controller(foco);
        // Clic en una sugerencia.
        let yo = Rc::downgrade(self);
        self.emergente.lista.connect_row_activated(move |_, fila| {
            if let Some(ed) = yo.upgrade() {
                ed.aceptar(fila.index() as usize);
            }
        });
        let yo = Rc::downgrade(self);
        self.emergente.lista.connect_row_selected(move |_, fila| {
            if let (Some(ed), Some(f)) = (yo.upgrade(), fila) {
                ed.mostrar_doc(f.index() as usize);
            }
        });
    }

    fn tecla(self: &Rc<Self>, tecla: gtk::gdk::Key, m: gtk::gdk::ModifierType) -> glib::Propagation {
        use gtk::gdk::Key;
        let visible = self.emergente.popover.is_visible();
        let sin_mods = (m & (gtk::gdk::ModifierType::CONTROL_MASK | gtk::gdk::ModifierType::ALT_MASK)).is_empty();
        if visible && sin_mods {
            match tecla {
                Key::Down | Key::Up | Key::Page_Down | Key::Page_Up => {
                    let n = self.emergente.sugerencias.borrow().len() as i32;
                    let actual = self.emergente.lista.selected_row().map(|r| r.index()).unwrap_or(0);
                    let paso = match tecla {
                        Key::Down => 1,
                        Key::Up => -1,
                        Key::Page_Down => 8,
                        _ => -8,
                    };
                    let nuevo = (actual + paso).clamp(0, (n - 1).max(0));
                    if let Some(r) = self.emergente.lista.row_at_index(nuevo) {
                        self.emergente.lista.select_row(Some(&r));
                        r.grab_focus();
                        self.vista.grab_focus();
                    }
                    return glib::Propagation::Stop;
                }
                Key::Return | Key::KP_Enter | Key::Tab => {
                    let i = self.emergente.lista.selected_row().map(|r| r.index()).unwrap_or(0);
                    self.aceptar(i as usize);
                    return glib::Propagation::Stop;
                }
                Key::Escape => {
                    self.emergente.popover.popdown();
                    return glib::Propagation::Stop;
                }
                _ => {}
            }
        }
        // Atajos del editor (configurables).
        let atajos = self.atajos.borrow().clone();
        for nombre in acciones::DEL_EDITOR {
            if acciones::coincide(&acciones::atajo(&atajos, nombre), tecla, m) {
                if nombre == "autocompletar" {
                    self.autocompletar();
                    return glib::Propagation::Stop;
                }
                if let Some(f) = self.al_accion.borrow().clone()
                    && f(nombre)
                {
                    return glib::Propagation::Stop;
                }
            }
        }
        if tecla == Key::Tab && sin_mods && !m.contains(gtk::gdk::ModifierType::SHIFT_MASK) && self.expandir_plantilla() {
            return glib::Propagation::Stop;
        }
        if tecla == Key::Escape
            && let Some(f) = self.al_accion.borrow().clone()
            && f("escape")
        {
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }

    fn al_cambiar_texto(self: &Rc<Self>) {
        self.generacion.set(self.generacion.get() + 1);
        if let Some(f) = self.al_cambiar.borrow().clone() {
            f();
        }
        if !self.propio {
            reprogramar(self, Temporizador::Resaltado, 120, |ed| ed.resaltar_sintaxis());
        }
        reprogramar(self, Temporizador::Validacion, 300, |ed| ed.validar());
        let abrir = self.disparar.replace(false) && self.autocompletado_auto.get();
        if abrir || self.emergente.popover.is_visible() {
            reprogramar(self, Temporizador::Completado, 120, |ed| ed.autocompletar_si_hay());
        }
    }

    // ───────────── Texto ─────────────

    pub fn texto(&self) -> String {
        let (a, b) = self.buffer.bounds();
        self.buffer.text(&a, &b, true).to_string()
    }

    pub fn poner_texto(&self, t: &str) {
        self.buffer.set_text(t);
        self.buffer.place_cursor(&self.buffer.start_iter());
    }

    pub fn dialecto(&self) -> Dialecto {
        self.dialecto.get()
    }

    pub fn poner_dialecto(&self, d: Dialecto) {
        self.dialecto.set(d);
    }

    pub fn poner_catalogo(self: &Rc<Self>, c: Arc<Catalogo>) {
        let distinto = !Arc::ptr_eq(&self.catalogo.borrow(), &c);
        *self.catalogo.borrow_mut() = c;
        if distinto {
            self.validar();
        }
    }

    pub fn catalogo(&self) -> Arc<Catalogo> {
        self.catalogo.borrow().clone()
    }

    /// Cursor en bytes.
    pub fn cursor(&self) -> usize {
        let it = self.buffer.iter_at_mark(&self.buffer.get_insert());
        caracter_a_byte(&self.texto(), it.offset() as usize)
    }

    /// Selección en bytes, si la hay.
    pub fn seleccion(&self) -> Option<Range<usize>> {
        let (a, b) = self.buffer.selection_bounds()?;
        let t = self.texto();
        Some(caracter_a_byte(&t, a.offset() as usize)..caracter_a_byte(&t, b.offset() as usize))
    }

    fn iter_en(&self, texto: &str, byte: usize) -> gtk::TextIter {
        self.buffer.iter_at_offset(byte_a_caracter(texto, byte) as i32)
    }

    /// Selecciona un rango (bytes) y lo hace visible.
    pub fn seleccionar(&self, r: Range<usize>) {
        let t = self.texto();
        let (a, b) = (self.iter_en(&t, r.start), self.iter_en(&t, r.end));
        self.buffer.select_range(&a, &b);
        let mut a2 = a;
        self.vista.scroll_to_iter(&mut a2, 0.1, false, 0.0, 0.0);
    }

    /// Sustituye un rango (bytes) por un texto.
    pub fn reemplazar(&self, r: Range<usize>, nuevo: &str) {
        let t = self.texto();
        let (mut a, mut b) = (self.iter_en(&t, r.start), self.iter_en(&t, r.end));
        self.buffer.begin_user_action();
        self.buffer.delete(&mut a, &mut b);
        self.buffer.insert(&mut a, nuevo);
        self.buffer.end_user_action();
    }

    /// Inserta en el cursor.
    pub fn insertar(&self, t: &str) {
        self.buffer.insert_at_cursor(t);
        self.vista.grab_focus();
    }

    /// Resalta un fragmento (bytes); `None` quita el resaltado.
    pub fn resaltar(&self, r: Option<Range<usize>>) {
        let (a, b) = self.buffer.bounds();
        self.buffer.remove_tag_by_name("resaltado", &a, &b);
        if let Some(r) = r {
            let t = self.texto();
            let (a, b) = (self.iter_en(&t, r.start), self.iter_en(&t, r.end));
            self.buffer.apply_tag_by_name("resaltado", &a, &b);
        }
    }

    /// Marca la sentencia que ha fallado (bytes); `None` quita la marca.
    pub fn marcar_error(&self, r: Option<Range<usize>>) {
        let (a, b) = self.buffer.bounds();
        self.buffer.remove_tag_by_name("error-ejecucion", &a, &b);
        if let Some(r) = r {
            let t = self.texto();
            let (a, b) = (self.iter_en(&t, r.start), self.iter_en(&t, r.end));
            self.buffer.apply_tag_by_name("error-ejecucion", &a, &b);
        }
    }

    /// Formatea la selección o el texto entero.
    pub fn formatear(&self, opciones: &dbcontroler_motor::sql::formato::OpcionesFormato) {
        let t = self.texto();
        let r = self.seleccion().unwrap_or(0..t.len());
        let nuevo = dbcontroler_motor::sql::formato::formatear(self.dialecto(), &t[r.clone()], opciones);
        self.reemplazar(r, &nuevo);
    }

    /// Comenta o descomenta las líneas de la selección (o la del cursor).
    pub fn comentar(&self) {
        let (mut a, mut b) = self.buffer.selection_bounds().unwrap_or_else(|| {
            let it = self.buffer.iter_at_mark(&self.buffer.get_insert());
            (it, it)
        });
        a.set_line_offset(0);
        if !b.ends_line() {
            b.forward_to_line_end();
        }
        let texto = self.buffer.text(&a, &b, true).to_string();
        let lineas: Vec<&str> = texto.split('\n').collect();
        let todas = lineas.iter().filter(|l| !l.trim().is_empty()).all(|l| l.trim_start().starts_with("--"));
        let nuevas: Vec<String> = lineas
            .iter()
            .map(|l| {
                if l.trim().is_empty() {
                    l.to_string()
                } else if todas {
                    let i = l.find("--").unwrap_or(0);
                    let resto = &l[i + 2..];
                    format!("{}{}", &l[..i], resto.strip_prefix(' ').unwrap_or(resto))
                } else {
                    format!("-- {l}")
                }
            })
            .collect();
        self.buffer.begin_user_action();
        self.buffer.delete(&mut a, &mut b);
        self.buffer.insert(&mut a, &nuevas.join("\n"));
        self.buffer.end_user_action();
    }

    /// Lleva el cursor al final.
    pub fn cursor_al_final(&self) {
        self.buffer.place_cursor(&self.buffer.end_iter());
        self.vista.grab_focus();
    }

    // ───────────── Tema y resaltado ─────────────

    fn aplicar_tema(&self, t: TemaEfectivo) {
        aplicar_esquema(&self.buffer, t);
        let tabla = self.buffer.tag_table();
        let oscuro = t == TemaEfectivo::Oscuro;
        let poner = |nombre: &str, color: &str| {
            if let Some(tag) = tabla.lookup(nombre) {
                tag.set_foreground(Some(color));
            }
        };
        poner("kw", if oscuro { "#cba6f7" } else { "#8839ef" });
        poner("cadena", if oscuro { "#a6e3a1" } else { "#40a02b" });
        poner("numero", if oscuro { "#fab387" } else { "#fe640b" });
        poner("comentario", if oscuro { "#7f849c" } else { "#7c7f93" });
        poner("parametro", if oscuro { "#f9e2af" } else { "#df8e1d" });
        poner("citado", if oscuro { "#94e2d5" } else { "#179299" });
        poner("operador", if oscuro { "#89dceb" } else { "#04a5e5" });
        if let Some(tag) = tabla.lookup("resaltado") {
            tag.set_background_rgba(Some(&gtk::gdk::RGBA::new(0.70, 0.75, 1.0, if oscuro { 0.22 } else { 0.35 })));
        }
    }

    /// Resaltado propio (sin GtkSourceView).
    fn resaltar_sintaxis(&self) {
        let t = self.texto();
        if t.len() > 2_000_000 {
            return;
        }
        let (a, b) = self.buffer.bounds();
        for n in ["kw", "cadena", "numero", "comentario", "parametro", "citado", "operador"] {
            self.buffer.remove_tag_by_name(n, &a, &b);
        }
        for tok in lexico::tokenizar_tolerante(self.dialecto(), &t) {
            let n = match tok.clase {
                ClaseToken::PalabraClave => "kw",
                ClaseToken::Texto => "cadena",
                ClaseToken::Numero => "numero",
                ClaseToken::Comentario => "comentario",
                ClaseToken::Parametro => "parametro",
                ClaseToken::IdentificadorCitado => "citado",
                ClaseToken::Operador => "operador",
                _ => continue,
            };
            let (x, y) = (self.iter_en(&t, tok.rango.start), self.iter_en(&t, tok.rango.end));
            self.buffer.apply_tag_by_name(n, &x, &y);
        }
    }

    // ───────────── Validación ─────────────

    /// Valida en otro hilo y subraya lo que encuentra.
    pub fn validar(self: &Rc<Self>) {
        let texto = self.texto();
        let cat = self.catalogo();
        let op = self.opciones_validacion.borrow().clone();
        let vez = self.generacion.get();
        let yo = Rc::downgrade(self);
        let h = gtk::gio::spawn_blocking(move || {
            if texto.trim().is_empty() {
                return (texto, Vec::new());
            }
            let d = validacion::validar(&cat, &texto, &op);
            (texto, d)
        });
        glib::spawn_future_local(async move {
            let Ok((texto, mut diags)) = h.await else { return };
            let Some(ed) = yo.upgrade() else { return };
            if ed.generacion.get() != vez {
                return;
            }
            // El nombre que se está escribiendo (el cursor al final o dentro
            // de él) no se da todavía por inexistente: el autocompletado ya
            // propone los que existen.
            let cursor = ed.cursor();
            *ed.callado.borrow_mut() = diags.iter().find(|d| escribiendo(d, cursor)).map(|d| d.rango.start..d.rango.end);
            diags.retain(|d| !escribiendo(d, cursor));
            let (a, b) = ed.buffer.bounds();
            for n in ["diag-error", "diag-aviso", "diag-consejo"] {
                ed.buffer.remove_tag_by_name(n, &a, &b);
            }
            for d in &diags {
                let n = match d.severidad {
                    Severidad::Error | Severidad::Peligro => "diag-error",
                    Severidad::Aviso => "diag-aviso",
                    _ => "diag-consejo",
                };
                let fin = if d.rango.end > d.rango.start { d.rango.end } else { (d.rango.start + 1).min(texto.len()) };
                let (x, y) = (ed.iter_en(&texto, d.rango.start), ed.iter_en(&texto, fin));
                ed.buffer.apply_tag_by_name(n, &x, &y);
            }
            *ed.diagnosticos.borrow_mut() = diags.clone();
            if let Some(f) = ed.al_diagnosticar.borrow().clone() {
                f(&diags);
            }
        });
    }

    // ───────────── Autocompletado ─────────────

    /// Abre el autocompletado en el cursor (Ctrl+Espacio).
    pub fn autocompletar(self: &Rc<Self>) {
        self.calcular_completado(true);
    }

    fn autocompletar_si_hay(self: &Rc<Self>) {
        self.calcular_completado(false);
    }

    fn calcular_completado(self: &Rc<Self>, forzado: bool) {
        let texto = self.texto();
        let cursor = self.cursor();
        let op = OpcionesCompletado {
            maximo: 80,
            mayusculas: self.mayusculas.get(),
            alias_automaticos: self.alias_automaticos.get(),
            difusa: true,
        };
        let cat = self.catalogo();
        let r = completado::completar(&cat, &texto, cursor, &op);
        let tras_punto = texto[..cursor].ends_with('.');
        if r.sugerencias.is_empty() || (!forzado && r.prefijo.is_empty() && !tras_punto) {
            self.emergente.popover.popdown();
            return;
        }
        // Si lo único que queda es justo lo escrito, no se molesta.
        if !forzado && r.sugerencias.len() == 1 && r.sugerencias[0].insertar.eq_ignore_ascii_case(&r.prefijo) {
            self.emergente.popover.popdown();
            return;
        }
        self.emergente.contexto.set_text(&titulo_contexto(&r.contexto).to_uppercase());
        let lista = &self.emergente.lista;
        while let Some(h) = lista.first_child() {
            lista.remove(&h);
        }
        for s in r.sugerencias.iter().take(60) {
            lista.append(&fila_sugerencia(s));
        }
        *self.emergente.sugerencias.borrow_mut() = r.sugerencias.into_iter().take(60).collect();
        *self.emergente.reemplazar.borrow_mut() = r.reemplazar;
        if let Some(f) = lista.row_at_index(0) {
            lista.select_row(Some(&f));
        }
        self.mostrar_doc(0);
        // Posición: debajo del cursor.
        let it = self.buffer.iter_at_mark(&self.buffer.get_insert());
        let rect = self.vista.iter_location(&it);
        let (x, y) = self.vista.buffer_to_window_coords(gtk::TextWindowType::Widget, rect.x(), rect.y());
        self.emergente.popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x, y, 1, rect.height().max(14))));
        self.emergente.popover.popup();
    }

    fn mostrar_doc(&self, i: usize) {
        let sug = self.emergente.sugerencias.borrow();
        let Some(s) = sug.get(i) else {
            self.emergente.doc.set_text("");
            return;
        };
        let mut m = format!("<b>{}</b>", escapar(&s.etiqueta));
        if let Some(d) = &s.detalle {
            m.push_str(&format!("\n<span alpha=\"70%\">{}</span>", escapar(d)));
        }
        if let Some(d) = &s.documentacion {
            m.push_str(&format!("\n\n{}", escapar(d)));
        }
        if s.insertar != s.etiqueta {
            m.push_str(&format!("\n\n<tt>{}</tt>", escapar(&crate::formato::recortar(&plantillas::expandir(&s.insertar).texto, 160))));
        }
        self.emergente.doc.set_markup(&m);
    }

    fn aceptar(self: &Rc<Self>, i: usize) {
        let Some(s) = self.emergente.sugerencias.borrow().get(i).cloned() else { return };
        let r = self.emergente.reemplazar.borrow().clone();
        self.emergente.popover.popdown();
        self.insertar_expandido(r, &s.insertar);
    }

    /// Inserta un texto con marcadores de plantilla en lugar de `r` y deja
    /// elegido el primer campo.
    fn insertar_expandido(&self, r: Range<usize>, cuerpo: &str) {
        let e = plantillas::expandir(cuerpo);
        let inicio = r.start;
        self.reemplazar(r, &e.texto);
        let destino = e
            .campos
            .iter()
            .find(|c| c.numero > 0)
            .or_else(|| e.campos.iter().find(|c| c.numero == 0))
            .and_then(|c| c.rangos.first().cloned());
        match destino {
            Some(d) => self.seleccionar(inicio + d.start..inicio + d.end),
            None => {
                let t = self.texto();
                let it = self.iter_en(&t, inicio + e.texto.len());
                self.buffer.place_cursor(&it);
            }
        }
        self.vista.grab_focus();
    }

    /// Escribir el atajo de una plantilla y pulsar Tab la expande.
    fn expandir_plantilla(&self) -> bool {
        if self.buffer.has_selection() {
            return false;
        }
        let texto = self.texto();
        let cursor = self.cursor();
        let antes = &texto[..cursor];
        let inicio = antes.rfind(|c: char| !(c.is_alphanumeric() || c == '_')).map(|i| i + antes[i..].chars().next().map(char::len_utf8).unwrap_or(1)).unwrap_or(0);
        let palabra = &antes[inicio..];
        if palabra.is_empty() {
            return false;
        }
        let Some(p) = plantillas::de_serie(self.dialecto()).into_iter().find(|p| p.atajo == palabra) else { return false };
        self.insertar_expandido(inicio..cursor, &p.cuerpo);
        true
    }

    /// Abre el autocompletado al final del texto (capturas).
    pub fn autocompletar_al_final(self: &Rc<Self>) {
        self.cursor_al_final();
        self.autocompletar();
    }
}

#[derive(Clone, Copy)]
enum Temporizador {
    Resaltado,
    Validacion,
    Completado,
}

impl EditorSql {
    fn temporizador(&self, t: Temporizador) -> &RefCell<Option<glib::SourceId>> {
        match t {
            Temporizador::Resaltado => &self.t_resaltado,
            Temporizador::Validacion => &self.t_validacion,
            Temporizador::Completado => &self.t_completado,
        }
    }
}

/// Programa `f` dentro de `ms`, anulando la llamada anterior si no ha llegado.
fn reprogramar(ed: &Rc<EditorSql>, cual: Temporizador, ms: u64, f: fn(&Rc<EditorSql>)) {
    if let Some(id) = ed.temporizador(cual).borrow_mut().take() {
        id.remove();
    }
    let yo = Rc::downgrade(ed);
    let id = glib::timeout_add_local_once(Duration::from_millis(ms), move || {
        if let Some(ed) = yo.upgrade() {
            ed.temporizador(cual).borrow_mut().take();
            f(&ed);
        }
    });
    *ed.temporizador(cual).borrow_mut() = Some(id);
}

fn titulo_contexto(c: &completado::Contexto) -> String {
    use completado::Contexto as C;
    match c {
        C::InicioSentencia => "Empezar una sentencia".into(),
        C::NombreTabla => "Tablas".into(),
        C::TrasJoin { .. } => "Uniones por clave foránea".into(),
        C::ColumnasDe { tabla } => format!("Columnas de {}", tabla.nombre),
        C::Expresion => "Columnas y funciones".into(),
        C::ListaSeleccion => "Columnas".into(),
        _ => "Sugerencias".into(),
    }
}

fn fila_sugerencia(s: &Sugerencia) -> gtk::ListBoxRow {
    let (letra, clase) = match s.tipo {
        TipoSugerencia::Esquema => ("E", "otro"),
        TipoSugerencia::Tabla => ("T", "tabla"),
        TipoSugerencia::Vista => ("V", "vista"),
        TipoSugerencia::Columna => ("C", "columna"),
        TipoSugerencia::Alias => ("A", "columna"),
        TipoSugerencia::Union => ("⋈", "union"),
        TipoSugerencia::PalabraClave => ("K", "clave"),
        TipoSugerencia::Funcion => ("ƒ", "funcion"),
        TipoSugerencia::Rutina => ("R", "funcion"),
        TipoSugerencia::Plantilla => ("✦", "plantilla"),
        #[allow(unreachable_patterns)]
        _ => ("·", "otro"),
    };
    let fila = widgets::hbox(8);
    let tipo = gtk::Label::new(Some(letra));
    tipo.add_css_class("tipo-sug");
    tipo.add_css_class(clase);
    fila.append(&tipo);
    let e = widgets::etiqueta(&s.etiqueta, &["sugerencia-texto"]);
    e.set_ellipsize(gtk::pango::EllipsizeMode::End);
    e.set_max_width_chars(44);
    e.set_width_chars(16);
    e.set_hexpand(true);
    fila.append(&e);
    if let Some(d) = &s.detalle {
        let l = widgets::etiqueta(&crate::formato::recortar(d, 28), &["sugerencia-detalle"]);
        fila.append(&l);
    }
    let r = gtk::ListBoxRow::new();
    r.set_child(Some(&fila));
    r
}

fn crear_emergente(vista: &gtk::TextView) -> Emergente {
    let popover = gtk::Popover::new();
    popover.add_css_class("completado");
    popover.set_has_arrow(false);
    popover.set_autohide(false);
    popover.set_can_focus(false);
    popover.set_position(gtk::PositionType::Bottom);
    popover.set_halign(gtk::Align::Start);
    let contexto = widgets::etiqueta("", &["contexto"]);
    let lista = gtk::ListBox::new();
    lista.add_css_class("lista-sugerencias");
    lista.set_selection_mode(gtk::SelectionMode::Single);
    lista.set_can_focus(false);
    let s = gtk::ScrolledWindow::new();
    s.set_child(Some(&lista));
    s.set_min_content_height(220);
    s.set_max_content_height(300);
    s.set_propagate_natural_height(true);
    s.set_min_content_width(330);
    s.set_hscrollbar_policy(gtk::PolicyType::Never);
    let izq = widgets::vbox(2);
    izq.append(&contexto);
    izq.append(&s);
    let doc = widgets::parrafo("", &["doc", "pequeno"]);
    doc.set_valign(gtk::Align::Start);
    doc.set_max_width_chars(34);
    doc.set_width_chars(30);
    let caja = widgets::hbox(6);
    caja.append(&izq);
    caja.append(&doc);
    popover.set_child(Some(&caja));
    popover.set_parent(vista);
    Emergente { popover, lista, contexto, doc, sugerencias: RefCell::new(Vec::new()), reemplazar: RefCell::new(0..0) }
}

fn crear_etiquetas(buffer: &gtk::TextBuffer) {
    let tabla = buffer.tag_table();
    let nueva = |nombre: &str| {
        let t = gtk::TextTag::new(Some(nombre));
        tabla.add(&t);
        t
    };
    let kw = nueva("kw");
    kw.set_weight(700);
    let _ = nueva("cadena");
    let _ = nueva("numero");
    let c = nueva("comentario");
    c.set_style(gtk::pango::Style::Italic);
    let _ = nueva("parametro");
    let _ = nueva("citado");
    let _ = nueva("operador");
    let e = nueva("diag-error");
    e.set_underline(gtk::pango::Underline::Error);
    e.set_underline_rgba(Some(&gtk::gdk::RGBA::new(0.95, 0.35, 0.45, 1.0)));
    let a = nueva("diag-aviso");
    a.set_underline(gtk::pango::Underline::Error);
    a.set_underline_rgba(Some(&gtk::gdk::RGBA::new(0.98, 0.80, 0.35, 1.0)));
    let co = nueva("diag-consejo");
    co.set_underline(gtk::pango::Underline::Single);
    co.set_underline_rgba(Some(&gtk::gdk::RGBA::new(0.54, 0.71, 0.98, 0.9)));
    let r = nueva("resaltado");
    r.set_background_rgba(Some(&gtk::gdk::RGBA::new(0.70, 0.75, 1.0, 0.22)));
    let x = nueva("error-ejecucion");
    x.set_background_rgba(Some(&gtk::gdk::RGBA::new(0.95, 0.55, 0.66, 0.16)));
    x.set_paragraph_background_rgba(Some(&gtk::gdk::RGBA::new(0.95, 0.55, 0.66, 0.08)));
}

// ───────────── GtkSourceView o GtkTextView ─────────────

#[cfg(feature = "sourceview")]
fn crear_vista() -> (gtk::TextView, gtk::TextBuffer, bool) {
    use sourceview5::prelude::*;
    instalar_esquemas();
    let buffer = sourceview5::Buffer::new(None);
    if let Some(l) = sourceview5::LanguageManager::default().language("sql") {
        buffer.set_language(Some(&l));
        buffer.set_highlight_syntax(true);
    }
    buffer.set_highlight_matching_brackets(true);
    let vista = sourceview5::View::with_buffer(&buffer);
    vista.set_show_line_numbers(true);
    vista.set_highlight_current_line(true);
    vista.set_auto_indent(true);
    vista.set_tab_width(2);
    vista.set_insert_spaces_instead_of_tabs(true);
    vista.set_smart_backspace(true);
    vista.set_show_line_marks(false);
    (vista.upcast(), buffer.upcast(), true)
}

#[cfg(not(feature = "sourceview"))]
fn crear_vista() -> (gtk::TextView, gtk::TextBuffer, bool) {
    let buffer = gtk::TextBuffer::new(None);
    let vista = gtk::TextView::with_buffer(&buffer);
    (vista, buffer, false)
}

#[cfg(feature = "sourceview")]
fn aplicar_esquema(buffer: &gtk::TextBuffer, t: TemaEfectivo) {
    use sourceview5::prelude::*;
    let Some(b) = buffer.downcast_ref::<sourceview5::Buffer>() else { return };
    let id = match t {
        TemaEfectivo::Oscuro => "dbcontroler-oscuro",
        TemaEfectivo::Claro => "dbcontroler-claro",
    };
    let m = sourceview5::StyleSchemeManager::default();
    let esquema = m.scheme(id).or_else(|| m.scheme(if t == TemaEfectivo::Oscuro { "Adwaita-dark" } else { "Adwaita" }));
    b.set_style_scheme(esquema.as_ref());
}

#[cfg(not(feature = "sourceview"))]
fn aplicar_esquema(_: &gtk::TextBuffer, _: TemaEfectivo) {}

/// ¿Es un aviso de tabla o columna inexistente sobre la palabra que se
/// está escribiendo?
fn escribiendo(d: &Diagnostico, cursor: usize) -> bool {
    matches!(d.codigo, CodigoDiagnostico::ColumnaInexistente | CodigoDiagnostico::TablaInexistente)
        && d.rango.start <= cursor
        && cursor <= d.rango.end
}

/// Esquemas de color propios (sin fondo: el cristal se ve detrás).
#[cfg(feature = "sourceview")]
fn instalar_esquemas() {
    use std::sync::Once;
    static HECHO: Once = Once::new();
    HECHO.call_once(|| {
        // En una carpeta permanente: GtkSourceView lee los archivos cuando
        // se pide el primer esquema, no al añadir la ruta.
        let carpeta = gtk::glib::user_data_dir().join("dbcontroler").join("esquemas");
        if std::fs::create_dir_all(&carpeta).is_err() {
            return;
        }
        let _ = std::fs::write(carpeta.join("dbcontroler-oscuro.xml"), esquema_xml(true));
        let _ = std::fs::write(carpeta.join("dbcontroler-claro.xml"), esquema_xml(false));
        let m = sourceview5::StyleSchemeManager::default();
        m.append_search_path(&carpeta.to_string_lossy());
        m.force_rescan();
    });
}

/// XML de un esquema de GtkSourceView con la paleta de la aplicación.
#[cfg(any(feature = "sourceview", test))]
pub fn esquema_xml(oscuro: bool) -> String {
    let (id, nombre, texto, kw, tipo, cad, num, com, fun, op, linea, num_lin, sel, par) = if oscuro {
        (
            "dbcontroler-oscuro", "DBcontroler oscuro", "#e6e3f5", "#cba6f7", "#f9e2af", "#a6e3a1", "#fab387", "#7f849c", "#89b4fa",
            "#89dceb", "#ffffff0d", "#e6e3f566", "#b4befe4d", "#b4befe4d",
        )
    } else {
        (
            "dbcontroler-claro", "DBcontroler claro", "#2a2540", "#8839ef", "#df8e1d", "#40a02b", "#fe640b", "#7c7f93", "#1e66f5",
            "#04a5e5", "#3c32640f", "#2a254073", "#7287fd47", "#7287fd40",
        )
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<style-scheme id="{id}" name="{nombre}" version="1.0">
  <author>Rafael Salas</author>
  <description>Cristal de DBcontroler</description>
  <style name="text" foreground="{texto}"/>
  <style name="selection" background="{sel}"/>
  <style name="current-line" background="{linea}"/>
  <style name="line-numbers" foreground="{num_lin}"/>
  <style name="current-line-number" foreground="{kw}" bold="true"/>
  <style name="bracket-match" background="{par}" bold="true"/>
  <style name="def:keyword" foreground="{kw}" bold="true"/>
  <style name="def:statement" foreground="{kw}" bold="true"/>
  <style name="def:type" foreground="{tipo}"/>
  <style name="def:string" foreground="{cad}"/>
  <style name="def:special-char" foreground="{num}"/>
  <style name="def:number" foreground="{num}"/>
  <style name="def:floating-point" foreground="{num}"/>
  <style name="def:decimal" foreground="{num}"/>
  <style name="def:boolean" foreground="{num}"/>
  <style name="def:comment" foreground="{com}" italic="true"/>
  <style name="def:function" foreground="{fun}"/>
  <style name="def:builtin" foreground="{fun}"/>
  <style name="def:operator" foreground="{op}"/>
  <style name="def:identifier" foreground="{texto}"/>
  <style name="def:preprocessor" foreground="{op}"/>
  <style name="def:special-constant" foreground="{num}"/>
</style-scheme>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esquemas_bien_formados() {
        for o in [true, false] {
            let x = esquema_xml(o);
            assert!(x.starts_with("<?xml"));
            assert_eq!(x.matches("<style ").count(), 22);
            assert!(x.contains("</style-scheme>"));
            // GtkSourceView solo entiende #rrggbb[aa], no rgba(…).
            assert!(!x.contains("rgba("), "{x}");
        }
    }
}
