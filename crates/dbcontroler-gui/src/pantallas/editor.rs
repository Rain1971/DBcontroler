//! Pestaña de editor SQL: barra con la conexión, el editor con sus ayudas,
//! la barra de avisos, el panel lateral de ayuda (explicación de la
//! consulta y errores traducidos) y el panel inferior con los resultados,
//! los mensajes, el historial y el plan.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use dbcontroler_motor::ejecucion::{Cancelacion, Cupo, EventoEjecucion, NivelMensaje, OrigenPeticion, Peticion};
use dbcontroler_motor::fachada::{IdConexion, OrigenExportacion};
use dbcontroler_motor::historial::Scripts;
use dbcontroler_motor::perfil::Entorno;
use dbcontroler_motor::sql::errores::{CategoriaError, ErrorTraducido};
use dbcontroler_motor::sql::validacion::{self, ClaseSentencia, Diagnostico, Severidad};
use dbcontroler_motor::sql::{explicacion, lexico};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::app::{App, ConexionUi, Pestana};
use crate::cuadricula::Cuadricula;
use crate::editor::EditorSql;
use crate::formato;
use crate::graficos::Grafico;
use crate::validaciones::estilo_severidad;
use crate::widgets::{self, TipoAviso};

/// Resultado de un conjunto en el panel inferior.
struct PanelResultado {
    raiz: gtk::Box,
    cuadricula: Rc<Cuadricula>,
    pila: gtk::Stack,
    grafico: RefCell<Option<Rc<Grafico>>>,
    mas: gtk::Revealer,
    texto_mas: gtk::Label,
}

/// Ejecución en marcha.
struct EnCurso {
    cancelacion: Cancelacion,
    cupo: Cupo,
    /// Esperando a que se pidan más filas (la ejecución sigue abierta).
    esperando: Cell<bool>,
    /// Ejecución pedida mientras tanto (`todo` o la sentencia del cursor):
    /// se lanza al cerrar esta.
    siguiente: Cell<Option<bool>>,
}

/// Pestaña de editor.
pub struct PestanaEditor {
    app: Weak<App>,
    /// La propia pestaña (para las respuestas que llegan después).
    yo: RefCell<Weak<PestanaEditor>>,
    raiz: gtk::Box,
    pub editor: Rc<EditorSql>,
    conexion: RefCell<Option<Rc<ConexionUi>>>,
    /// Perfil de una pestaña restaurada que aún no se ha conectado.
    perfil_pendiente: Cell<Option<Uuid>>,
    /// Y su base.
    base_pendiente: RefCell<Option<String>>,
    sel_conexion: gtk::DropDown,
    ids: RefCell<Vec<IdConexion>>,
    cambiando_sel: Cell<bool>,
    /// Base en la que trabaja la pestaña (`None` = la de la conexión). Cada
    /// ejecución la pide a la sesión, que es compartida: un USE de otra
    /// pestaña no le afecta, y un USE de esta la cambia.
    base: RefCell<Option<String>>,
    sel_base: gtk::DropDown,
    lista_bases: RefCell<Vec<String>>,
    cambiando_base: Cell<bool>,
    limite: gtk::SpinButton,
    abajo: gtk::Notebook,
    pag_mensajes: gtk::Box,
    mensajes: gtk::ListBox,
    ayuda: gtk::Box,
    revelador_ayuda: gtk::Revealer,
    barra_diag: gtk::Box,
    ejecutar: gtk::Button,
    cancelar: gtk::Button,
    rueda: gtk::Spinner,
    estado: gtk::Label,
    en_curso: RefCell<Option<EnCurso>>,
    paneles: RefCell<Vec<Rc<PanelResultado>>>,
    pagina_plan: RefCell<Option<gtk::Widget>>,
    /// La vista del plan vive mientras su página está abierta.
    vista_plan: RefCell<Option<Rc<crate::pantallas::plan::VistaPlan>>>,
    titulo: RefCell<String>,
    script: RefCell<Option<String>>,
    modificado: Cell<bool>,
    /// Qué muestra el panel de ayuda: 0 la ayuda, 1 la explicación de la
    /// consulta, 2 un error. Al editar, la explicación se rehace y el error
    /// se quita (ya no corresponden al texto).
    contenido_ayuda: Cell<u8>,
    rehacer_ayuda: RefCell<Option<glib::SourceId>>,
    ultimo_estado: RefCell<(String, String)>,
}

thread_local! {
    static NUMERO: Cell<u32> = const { Cell::new(0) };
}

/// Abre una pestaña de editor nueva en la base de la conexión.
pub fn abrir(app: &Rc<App>, c: Option<Rc<ConexionUi>>, texto: &str) -> Rc<PestanaEditor> {
    abrir_en(app, c, None, texto)
}

/// Abre una pestaña de editor nueva en una base (la de un objeto del árbol,
/// la de la pestaña desde la que se abre…; `None` = la de la conexión).
pub fn abrir_en(app: &Rc<App>, c: Option<Rc<ConexionUi>>, base: Option<String>, texto: &str) -> Rc<PestanaEditor> {
    let n = NUMERO.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    let titulo = match &c {
        Some(c) => format!("Consulta {n} · {}", c.perfil.nombre),
        None => format!("Consulta {n}"),
    };
    let p = PestanaEditor::new(app, c, base, texto, &titulo);
    app.anadir_pestana(p.clone());
    p.editor.vista.grab_focus();
    p
}

/// Avisa a los editores de una conexión de que su catálogo ha cambiado.
pub fn catalogo_actualizado(app: &App, id: IdConexion) {
    for p in app.pestanas() {
        if let Some(e) = p.como_any().downcast_ref::<PestanaEditor>()
            && e.conexion.borrow().as_ref().is_some_and(|c| c.id == id)
        {
            e.editor.poner_catalogo(e.catalogo());
        }
    }
}

impl PestanaEditor {
    fn new(app: &Rc<App>, c: Option<Rc<ConexionUi>>, base: Option<String>, texto: &str, titulo: &str) -> Rc<PestanaEditor> {
        let dialecto = c.as_ref().map(|c| c.dialecto()).unwrap_or(dbcontroler_motor::Dialecto::Postgres);
        let editor = EditorSql::new(dialecto);
        {
            let p = app.prefs.borrow();
            editor.autocompletado_auto.set(p.autocompletado_auto);
            editor.alias_automaticos.set(p.alias_automaticos);
            editor.mayusculas.set(p.palabras_mayusculas);
            *editor.atajos.borrow_mut() = p.atajos.clone();
            *editor.opciones_validacion.borrow_mut() = p.opciones_validacion();
        }
        editor.poner_texto(texto);

        // Barra superior.
        let barra = widgets::hbox(6);
        barra.add_css_class("barra-herramientas");
        let sel_conexion = gtk::DropDown::from_strings(&[]);
        sel_conexion.set_tooltip_text(Some("Conexión de esta pestaña"));
        barra.append(&sel_conexion);
        let sel_base = gtk::DropDown::from_strings(&[]);
        sel_base.set_tooltip_text(Some("Base de datos de esta pestaña: las consultas se ejecutan en ella"));
        sel_base.set_visible(false);
        barra.append(&sel_base);
        let ejecutar = widgets::boton("Ejecutar", Some("media-playback-start-symbolic"), "principal");
        ejecutar.set_tooltip_text(Some("Ejecutar la sentencia del cursor o la selección (Ctrl+Intro)"));
        let script = widgets::boton_icono("media-seek-forward-symbolic", "Ejecutar el script entero (Ctrl+Mayús+Intro)");
        let cancelar = widgets::boton_icono("media-playback-stop-symbolic", "Cancelar (Esc o Ctrl+.)");
        cancelar.set_sensitive(false);
        let rueda = widgets::rueda();
        rueda.set_visible(false);
        barra.append(&ejecutar);
        barra.append(&script);
        barra.append(&cancelar);
        barra.append(&rueda);
        barra.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        // Solo iconos (con su explicación al pasar el ratón): la barra
        // cabe en ventanas estrechas y el estado no se recorta.
        let plan = widgets::boton_icono("view-paged-symbolic", "Plan de ejecución (Ctrl+Mayús+E)");
        let explicar = widgets::boton_icono("help-faq-symbolic", "Explicar la consulta en español (Ctrl+E)");
        let formatear = widgets::boton_icono("format-justify-left-symbolic", "Formatear (Ctrl+Mayús+F)");
        barra.append(&plan);
        barra.append(&explicar);
        barra.append(&formatear);
        barra.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        let constructor = widgets::boton_icono("applications-engineering-symbolic", "Abrir la consulta en el constructor visual");
        let asistente = widgets::boton_icono("starred-symbolic", "Asistente «¿Qué quieres consultar?» (Ctrl+Mayús+A)");
        asistente.set_action_name(Some("win.asistente"));
        barra.append(&constructor);
        barra.append(&asistente);
        let estado = widgets::etiqueta("", &["dim", "pequeno", "numero"]);
        estado.set_ellipsize(gtk::pango::EllipsizeMode::End);
        estado.set_hexpand(true);
        estado.set_margin_start(8);
        barra.append(&estado);
        let limite = gtk::SpinButton::with_range(0.0, 1_000_000.0, 100.0);
        limite.set_value(app.prefs.borrow().limite_filas as f64);
        limite.set_width_chars(4);
        limite.set_tooltip_text(Some("Filas que se piden de una vez (0 = todas)"));
        barra.append(&limite);
        let guardar = widgets::boton_icono("document-save-symbolic", "Guardar como script (Ctrl+S)");
        let ayuda_b = gtk::ToggleButton::new();
        ayuda_b.set_icon_name("dialog-information-symbolic");
        ayuda_b.add_css_class("icono");
        ayuda_b.set_tooltip_text(Some("Panel de ayuda"));
        barra.append(&guardar);
        barra.append(&ayuda_b);

        // Editor, avisos y ayuda.
        let barra_diag = widgets::hbox(8);
        barra_diag.add_css_class("barra-diagnosticos");
        barra_diag.set_visible(false);
        let izq = widgets::vbox(0);
        izq.add_css_class("editor-marco");
        izq.append(&editor.raiz);
        izq.append(&barra_diag);
        izq.set_hexpand(true);
        let ayuda = widgets::vbox(10);
        ayuda.add_css_class("ayuda");
        let ayuda_s = widgets::desplazable(&ayuda);
        ayuda_s.set_size_request(300, -1);
        let revelador_ayuda = gtk::Revealer::new();
        revelador_ayuda.set_transition_type(gtk::RevealerTransitionType::SlideLeft);
        revelador_ayuda.set_child(Some(&ayuda_s));
        let arriba = widgets::hbox(0);
        arriba.append(&izq);
        arriba.append(&revelador_ayuda);

        // Panel inferior.
        let abajo = gtk::Notebook::new();
        abajo.set_scrollable(true);
        abajo.set_show_border(false);
        let mensajes = gtk::ListBox::new();
        mensajes.add_css_class("cristal");
        mensajes.set_selection_mode(gtk::SelectionMode::None);
        let pag_mensajes = widgets::vbox(0);
        pag_mensajes.append(&widgets::desplazable(&mensajes));
        abajo.append_page(&pag_mensajes, Some(&gtk::Label::new(Some("Mensajes"))));

        let paned = gtk::Paned::new(gtk::Orientation::Vertical);
        paned.set_start_child(Some(&arriba));
        paned.set_end_child(Some(&abajo));
        paned.set_resize_start_child(true);
        paned.set_shrink_end_child(true);
        paned.set_position(330);
        paned.set_vexpand(true);

        let raiz = widgets::vbox(0);
        raiz.append(&widgets::barra_desplazable(&barra));
        raiz.append(&paned);

        let p = Rc::new(PestanaEditor {
            app: Rc::downgrade(app),
            yo: RefCell::new(Weak::new()),
            raiz,
            editor,
            conexion: RefCell::new(None),
            perfil_pendiente: Cell::new(None),
            base_pendiente: RefCell::new(None),
            sel_conexion,
            ids: RefCell::new(Vec::new()),
            cambiando_sel: Cell::new(false),
            base: RefCell::new(None),
            sel_base,
            lista_bases: RefCell::new(Vec::new()),
            cambiando_base: Cell::new(false),
            limite,
            abajo,
            pag_mensajes,
            mensajes,
            ayuda,
            revelador_ayuda,
            barra_diag,
            ejecutar: ejecutar.clone(),
            cancelar: cancelar.clone(),
            rueda,
            estado,
            en_curso: RefCell::new(None),
            paneles: RefCell::new(Vec::new()),
            pagina_plan: RefCell::new(None),
            vista_plan: RefCell::new(None),
            titulo: RefCell::new(titulo.to_string()),
            script: RefCell::new(None),
            modificado: Cell::new(false),
            contenido_ayuda: Cell::new(0),
            rehacer_ayuda: RefCell::new(None),
            ultimo_estado: RefCell::new((String::new(), String::new())),
        });
        *p.yo.borrow_mut() = Rc::downgrade(&p);
        p.poner_conexion_en(c, base);
        p.ayuda_inicial();
        if !app.prefs.borrow().panel_inferior_visible {
            p.abajo.set_visible(false);
        }
        // Historial de la conexión.
        let yo = Rc::downgrade(&p);
        let (hist, _) = crate::pantallas::historial::lista(
            app,
            Rc::new(move || yo.upgrade().and_then(|p| p.conexion.borrow().as_ref().map(|c| c.perfil.id))),
            {
                let yo = Rc::downgrade(&p);
                Rc::new(move |e: dbcontroler_motor::historial::EntradaHistorial| {
                    if let Some(p) = yo.upgrade() {
                        p.editor.cursor_al_final();
                        let prefijo = if p.editor.texto().trim().is_empty() { "" } else { "\n\n" };
                        p.editor.insertar(&format!("{prefijo}{}", e.sql));
                        // Se ejecutó en otra base: se avisa (aquí se
                        // ejecutaría en la de la pestaña).
                        if let (Some(b), Some(app)) = (e.base.as_ref(), p.app.upgrade())
                            && p.base().is_some_and(|x| !x.eq_ignore_ascii_case(b))
                        {
                            app.avisos.mostrar(
                                &format!("Esa consulta se ejecutó en la base «{b}» y esta pestaña está en «{}»: cambie la base en la barra si hace falta", p.base().unwrap_or_default()),
                                TipoAviso::Info,
                            );
                        }
                    }
                })
            },
        );
        p.abajo.append_page(&hist, Some(&gtk::Label::new(Some("Historial"))));

        // Señales.
        let a = |f: fn(&Rc<PestanaEditor>)| {
            let yo = Rc::downgrade(&p);
            move |_: &gtk::Button| {
                if let Some(p) = yo.upgrade() {
                    f(&p);
                }
            }
        };
        ejecutar.connect_clicked(a(|p| p.ejecutar(false)));
        script.connect_clicked(a(|p| p.ejecutar(true)));
        cancelar.connect_clicked(a(|p| p.cancelar()));
        plan.connect_clicked(a(|p| p.plan(false)));
        explicar.connect_clicked(a(|p| p.explicar()));
        formatear.connect_clicked(a(|p| p.formatear()));
        guardar.connect_clicked(a(|p| p.guardar()));
        constructor.connect_clicked(a(|p| p.abrir_constructor()));
        {
            let yo = Rc::downgrade(&p);
            ayuda_b.connect_toggled(move |b| {
                if let Some(p) = yo.upgrade() {
                    p.revelador_ayuda.set_reveal_child(b.is_active());
                }
            });
            let ayuda_b2 = ayuda_b.clone();
            p.revelador_ayuda.connect_reveal_child_notify(move |r| {
                if ayuda_b2.is_active() != r.reveals_child() {
                    ayuda_b2.set_active(r.reveals_child());
                }
            });
        }
        {
            let yo = Rc::downgrade(&p);
            p.sel_conexion.connect_selected_notify(move |d| {
                let Some(p) = yo.upgrade() else { return };
                if p.cambiando_sel.get() {
                    return;
                }
                let Some(app) = p.app.upgrade() else { return };
                let id = p.ids.borrow().get(d.selected() as usize).copied();
                if let Some(c) = id.and_then(|id| app.conexion(id)) {
                    // Después de la señal: poner la conexión cambia el modelo
                    // de los desplegables, y cambiarlo mientras el propio
                    // desplegable emite su aviso cierra la aplicación.
                    glib::idle_add_local_once(move || {
                        p.poner_conexion(Some(c));
                        app.actualizar_estado();
                    });
                }
            });
            let yo = Rc::downgrade(&p);
            p.sel_base.connect_selected_notify(move |d| {
                let Some(p) = yo.upgrade() else { return };
                if p.cambiando_base.get() {
                    return;
                }
                let elegida = p.lista_bases.borrow().get(d.selected() as usize).cloned();
                if let Some(b) = elegida {
                    // Igual que con la conexión: fuera de la señal.
                    glib::idle_add_local_once(move || p.poner_base(Some(b)));
                }
            });
        }
        {
            let yo = Rc::downgrade(&p);
            *p.editor.al_accion.borrow_mut() = Some(Rc::new(move |nombre: &str| {
                let Some(p) = yo.upgrade() else { return false };
                if nombre == "escape" {
                    if p.en_curso.borrow().is_some() {
                        p.cancelar();
                        return true;
                    }
                    return false;
                }
                p.accion(nombre)
            }));
            let yo = Rc::downgrade(&p);
            *p.editor.al_diagnosticar.borrow_mut() = Some(Rc::new(move |d: &[Diagnostico]| {
                if let Some(p) = yo.upgrade() {
                    p.mostrar_diagnosticos(d);
                }
            }));
            let yo = Rc::downgrade(&p);
            *p.editor.al_cambiar.borrow_mut() = Some(Rc::new(move || {
                let Some(p) = yo.upgrade() else { return };
                if !p.modificado.replace(true) {
                    p.editor.marcar_error(None);
                }
                p.ayuda_desfasada();
            }));
            let yo = Rc::downgrade(&p);
            *p.editor.al_mover.borrow_mut() = Some(Rc::new(move |l, c| {
                if let Some(p) = yo.upgrade()
                    && let Some(app) = p.app.upgrade()
                    && app.pestana_activa().is_some_and(|x| x.raiz() == p.raiz.clone().upcast::<gtk::Widget>())
                {
                    app.estado.poner_posicion(&format!("Lín {l}, col {c}"));
                }
            }));
        }
        p
    }

    // ───────────── Conexión ─────────────

    fn poner_conexion(&self, c: Option<Rc<ConexionUi>>) {
        self.poner_conexion_en(c, None);
    }

    /// Pone la conexión y la base de la pestaña. Sin base: la que ya tenía
    /// si la conexión es la misma; si no, la de la conexión.
    fn poner_conexion_en(&self, c: Option<Rc<ConexionUi>>, base: Option<String>) {
        let misma = matches!((&c, self.conexion.borrow().as_ref()), (Some(a), Some(b)) if a.id == b.id);
        if let Some(c) = &c {
            self.editor.poner_dialecto(c.dialecto());
            *self.conexion.borrow_mut() = Some(c.clone());
            let base = match base {
                Some(b) => Some(b),
                None if misma => self.base.borrow().clone(),
                None => c.base_trabajo(),
            };
            *self.base.borrow_mut() = base.filter(|_| c.motor() != dbcontroler_motor::Motor::Sqlite);
            self.pedir_catalogo();
            let e = self.editor.clone();
            e.poner_catalogo(self.catalogo());
        } else {
            *self.conexion.borrow_mut() = None;
            *self.base.borrow_mut() = None;
        }
        self.rellenar_conexiones();
        self.rellenar_bases();
    }

    /// Cambia la base de la pestaña (selector o USE ejecutado en ella).
    fn poner_base(&self, base: Option<String>) {
        if *self.base.borrow() == base {
            return;
        }
        *self.base.borrow_mut() = base;
        self.pedir_catalogo();
        self.editor.poner_catalogo(self.catalogo());
        self.rellenar_conexiones();
        self.rellenar_bases();
        if let Some(app) = self.app.upgrade() {
            app.actualizar_estado();
        }
    }

    /// Base de la pestaña.
    pub fn base(&self) -> Option<String> {
        self.base.borrow().clone()
    }

    /// Catálogo de la base de la pestaña.
    fn catalogo(&self) -> std::sync::Arc<dbcontroler_motor::sql::Catalogo> {
        match self.conexion.borrow().as_ref() {
            Some(c) => c.catalogo_de(self.base.borrow().as_deref()),
            None => std::sync::Arc::new(dbcontroler_motor::sql::Catalogo::vacio(self.editor.dialecto())),
        }
    }

    /// Pide el catálogo de la base de la pestaña si es otra.
    fn pedir_catalogo(&self) {
        if let (Some(app), Some(c)) = (self.app.upgrade(), self.conexion.borrow().clone()) {
            app.cargar_catalogo_de(&c, self.base.borrow().as_deref());
        }
    }

    /// Selector de bases (no en SQLite). Se rellena con las que ya se
    /// conocen y, la primera vez, cuando llega la lista de la conexión.
    fn rellenar_bases(&self) {
        let Some(app) = self.app.upgrade() else { return };
        let Some(c) = self.conexion.borrow().clone() else {
            self.sel_base.set_visible(false);
            return;
        };
        if c.motor() == dbcontroler_motor::Motor::Sqlite {
            self.sel_base.set_visible(false);
            return;
        }
        let conocidas = c.bases.borrow().clone();
        match conocidas {
            Some(lista) => self.pintar_bases(&lista),
            None => {
                self.pintar_bases(&[]);
                let yo = self.yo.borrow().clone();
                app.con_bases(&c, move |_| {
                    if let Some(p) = yo.upgrade() {
                        p.rellenar_bases();
                    }
                });
            }
        }
    }

    fn pintar_bases(&self, bases: &[String]) {
        let base = self.base.borrow().clone();
        let mut v: Vec<String> = bases.to_vec();
        if let Some(b) = &base
            && !v.iter().any(|x| x == b)
        {
            v.insert(0, b.clone());
        }
        self.cambiando_base.set(true);
        let refs: Vec<&str> = v.iter().map(String::as_str).collect();
        self.sel_base.set_model(Some(&gtk::StringList::new(&refs)));
        if let Some(i) = base.as_ref().and_then(|b| v.iter().position(|x| x == b)) {
            self.sel_base.set_selected(i as u32);
        }
        self.sel_base.set_visible(!v.is_empty());
        *self.lista_bases.borrow_mut() = v;
        self.cambiando_base.set(false);
    }

    fn rellenar_conexiones(&self) {
        let Some(app) = self.app.upgrade() else { return };
        let abiertas: Vec<Rc<ConexionUi>> = app.conexiones.borrow().values().cloned().collect();
        // La de la pestaña, con la base de la pestaña.
        let propia = self.conexion.borrow().as_ref().map(|c| c.id);
        let base = self.base.borrow().clone();
        let mut nombres: Vec<String> =
            abiertas.iter().map(|c| if Some(c.id) == propia { c.descripcion_en(base.as_deref()) } else { c.descripcion() }).collect();
        let mut ids: Vec<IdConexion> = abiertas.iter().map(|c| c.id).collect();
        let actual = self.conexion.borrow().as_ref().map(|c| c.id);
        if actual.is_none() {
            nombres.insert(0, "Elija una conexión…".into());
            ids.insert(0, IdConexion(u64::MAX));
        }
        self.cambiando_sel.set(true);
        let refs: Vec<&str> = nombres.iter().map(String::as_str).collect();
        self.sel_conexion.set_model(Some(&gtk::StringList::new(&refs)));
        let pos = actual.and_then(|a| ids.iter().position(|i| *i == a)).unwrap_or(0);
        self.sel_conexion.set_selected(pos as u32);
        *self.ids.borrow_mut() = ids;
        self.cambiando_sel.set(false);
    }

    /// Conexión de la pestaña; si es una pestaña restaurada, la abre.
    fn con_conexion(self: &Rc<Self>, f: impl FnOnce(&Rc<Self>, Rc<ConexionUi>) + 'static) {
        if let Some(c) = self.conexion.borrow().clone() {
            f(self, c);
            return;
        }
        let Some(app) = self.app.upgrade() else { return };
        match self.perfil_pendiente.get() {
            Some(perfil) if app.perfil(perfil).is_some() => {
                let yo = self.clone();
                app.con_conexion(perfil, move |c| {
                    yo.perfil_pendiente.set(None);
                    let base = yo.base_pendiente.borrow_mut().take();
                    yo.poner_conexion_en(Some(c.clone()), base);
                    f(&yo, c);
                });
            }
            _ => app.avisos.mostrar("Elija antes una conexión en la barra de la pestaña", TipoAviso::Info),
        }
    }

    // ───────────── Ejecutar ─────────────

    /// SQL que se ejecuta y su posición en el editor.
    fn sql_a_ejecutar(&self, todo: bool) -> Option<(String, usize)> {
        let texto = self.editor.texto();
        let texto_limpio = dbcontroler_motor::sql::constructor::quitar_anotacion(&texto).to_string();
        if let Some(r) = self.editor.seleccion()
            && !todo
        {
            return Some((texto[r.clone()].to_string(), r.start));
        }
        if todo {
            return Some((texto_limpio, 0));
        }
        let s = lexico::sentencia_en(self.editor.dialecto(), &texto_limpio, self.editor.cursor().min(texto_limpio.len()))?;
        Some((s.texto, s.rango.start))
    }

    pub fn ejecutar_todo(self: &Rc<Self>) {
        self.ejecutar(true);
    }

    fn ejecutar(self: &Rc<Self>, todo: bool) {
        if let Some(e) = self.en_curso.borrow().as_ref() {
            if e.esperando.get() {
                // Un resultado a medias no bloquea: se cierra y se lanza la
                // nueva en cuanto termine.
                e.siguiente.set(Some(todo));
                e.cupo.cerrar();
            } else if let Some(app) = self.app.upgrade() {
                app.avisos.mostrar("Hay una consulta en marcha: espere a que termine o cancélela (Esc)", TipoAviso::Info);
            }
            return;
        }
        self.con_conexion(move |yo, c| {
            let Some((sql, base)) = yo.sql_a_ejecutar(todo) else { return };
            if sql.trim().is_empty() {
                if let Some(app) = yo.app.upgrade() {
                    app.avisos.mostrar("No hay nada que ejecutar: escriba una consulta", TipoAviso::Info);
                }
                return;
            }
            yo.comprobar_y_lanzar(&c, sql, base, false);
        });
    }

    /// Comprueba si hay que confirmar y lanza la ejecución.
    fn comprobar_y_lanzar(self: &Rc<Self>, c: &Rc<ConexionUi>, sql: String, base: usize, confirmada: bool) {
        let Some(app) = self.app.upgrade() else { return };
        if confirmada {
            self.lanzar(c, sql, base, true);
            return;
        }
        // Un script grande no se analiza aquí (congelaría la ventana): el
        // motor hace las mismas comprobaciones en otro hilo y pide
        // confirmación si hace falta.
        if sql.len() > 256 * 1024 {
            self.lanzar(c, sql, base, false);
            return;
        }
        let d = c.dialecto();
        let diags = validacion::validar(&self.catalogo(), &sql, &app.prefs.borrow().opciones_validacion());
        let peligros: Vec<&Diagnostico> = diags.iter().filter(|x| x.severidad == Severidad::Peligro).collect();
        let modifica = lexico::dividir_sentencias(d, &sql).iter().any(|s| {
            !matches!(validacion::clasificar(d, &s.texto), ClaseSentencia::Lectura | ClaseSentencia::Transaccion)
        });
        if peligros.is_empty() && !(c.perfil.confirma_todo() && modifica) {
            self.lanzar(c, sql, base, false);
            return;
        }
        let motivos: Vec<String> = if peligros.is_empty() {
            vec![format!("La conexión «{}» es de {} y la sentencia modifica datos.", c.perfil.nombre, c.perfil.entorno.nombre().to_lowercase())]
        } else {
            peligros.iter().map(|p| p.mensaje.clone()).collect()
        };
        self.confirmar(c, sql, base, motivos, !peligros.is_empty());
    }

    fn confirmar(self: &Rc<Self>, c: &Rc<ConexionUi>, sql: String, base: usize, motivos: Vec<String>, peligro: bool) {
        let Some(app) = self.app.upgrade() else { return };
        let cuerpo = widgets::vbox(12);
        let fila = widgets::hbox(8);
        fila.append(&crate::iconos::motor(c.motor(), 20));
        // La base en la que se va a ejecutar: la de la pestaña.
        fila.append(&widgets::etiqueta(&c.descripcion_en(self.base().as_deref()), &["titulo-tarjeta"]));
        if c.perfil.entorno != Entorno::Ninguno {
            fila.append(&widgets::chip_entorno(c.perfil.entorno));
        }
        cuerpo.append(&fila);
        for m in &motivos {
            cuerpo.append(&widgets::caja_mensaje(if peligro { "caja-error" } else { "aviso-importante" }, "dialog-warning-symbolic", m));
        }
        let codigo = widgets::etiqueta(&formato::recortar(&sql, 1200), &["monoespacio"]);
        codigo.set_wrap(true);
        codigo.set_selectable(true);
        codigo.set_max_width_chars(70);
        cuerpo.append(&codigo);
        let escribir = peligro && c.perfil.entorno == Entorno::Produccion;
        let objeto = objeto_afectado(c.dialecto(), &sql).unwrap_or_else(|| c.perfil.nombre.clone());
        let entrada = gtk::Entry::new();
        if escribir {
            cuerpo.append(&widgets::parrafo(&format!("Es una conexión de producción: escriba «{objeto}» para confirmar."), &["error-texto"]));
            cuerpo.append(&entrada);
        }
        let (yo, c2) = (self.clone(), c.clone());
        widgets::dialogo(
            app.ventana.upcast_ref(),
            if peligro { "Sentencia peligrosa" } else { "Confirmar la sentencia" },
            &cuerpo,
            &[("Cancelar", "cristal"), ("Ejecutar", if peligro { "peligro" } else { "principal" })],
            move |r, _| {
                if r != Some(1) {
                    return true;
                }
                if escribir && entrada.text().trim() != objeto {
                    entrada.add_css_class("error");
                    return false;
                }
                yo.lanzar(&c2, sql.clone(), base, true);
                true
            },
        );
    }

    fn limite_filas(&self) -> u64 {
        self.limite.value() as u64
    }

    fn lanzar(self: &Rc<Self>, c: &Rc<ConexionUi>, sql: String, base: usize, confirmada: bool) {
        let Some(app) = self.app.upgrade() else { return };
        c.cerrar_esperas();
        self.limpiar_resultados();
        self.editor.marcar_error(None);
        let mut peticion = Peticion::new(sql.clone());
        peticion.origen = OrigenPeticion::Editor;
        peticion.confirmada = confirmada;
        // En la base de la pestaña, aunque otra pestaña de la misma conexión
        // haya cambiado la de la sesión.
        peticion.base = self.base();
        peticion.tamano_lote = app.prefs.borrow().tamano_lote;
        let limite = self.limite_filas();
        let cupo = if limite == 0 { Cupo::ilimitado() } else { Cupo::con(limite) };
        let ej = app.servicio.ejecutar(c.id, peticion, cupo.clone());
        *self.en_curso.borrow_mut() =
            Some(EnCurso { cancelacion: ej.cancelacion.clone(), cupo: ej.cupo.clone(), esperando: Cell::new(false), siguiente: Cell::new(None) });
        self.ejecutar.set_sensitive(false);
        self.cancelar.set_sensitive(true);
        self.rueda.set_visible(true);
        let inicio = Instant::now();
        self.estado.set_text("Ejecutando…");
        // Reloj mientras dura.
        {
            let yo = Rc::downgrade(self);
            glib::timeout_add_local(Duration::from_millis(200), move || {
                let Some(p) = yo.upgrade() else { return glib::ControlFlow::Break };
                match p.en_curso.borrow().as_ref() {
                    None => return glib::ControlFlow::Break,
                    // No se pisa el «Esperando…».
                    Some(e) if e.esperando.get() => return glib::ControlFlow::Continue,
                    Some(_) => {}
                }
                p.estado.set_text(&format!("Ejecutando… {}", formato::duracion(inicio.elapsed())));
                glib::ControlFlow::Continue
            });
        }
        let yo = self.clone();
        let c = c.clone();
        let max_bytes = app.prefs.borrow().memoria_max_mib as usize * 1024 * 1024;
        glib::spawn_future_local(async move {
            let mut rango_actual: Range<usize> = base..base + sql.len();
            let mut panel: Option<Rc<PanelResultado>> = None;
            let mut sentencias_sql: Vec<(Range<usize>, String)> = Vec::new();
            let mut total_filas: u64 = 0;
            let mut hubo_error = false;
            let mut primero = true;
            while let Ok(ev) = ej.eventos.recv().await {
                match ev {
                    EventoEjecucion::Sentencia { sql, rango, .. } => {
                        rango_actual = base + rango.start..base + rango.end;
                        sentencias_sql.push((rango_actual.clone(), sql));
                    }
                    EventoEjecucion::Columnas { conjunto, columnas, .. } => {
                        if conjunto > 0 && limite > 0 {
                            ej.cupo.ampliar(Some(limite));
                        }
                        let sql_conj = sentencias_sql.last().map(|x| x.1.clone()).unwrap_or_default();
                        let p = yo.nuevo_panel(&c, conjunto, columnas, sql_conj, ej.cupo.clone());
                        if primero {
                            primero = false;
                            if let Some(i) = yo.abajo.page_num(&p.raiz) {
                                yo.abajo.set_current_page(Some(i));
                            }
                        }
                        panel = Some(p);
                    }
                    EventoEjecucion::Filas { filas, .. } => {
                        total_filas += filas.len() as u64;
                        if let Some(p) = &panel {
                            p.cuadricula.anadir(filas);
                            if p.cuadricula.bytes() > max_bytes {
                                ej.cupo.cerrar();
                                if let Some(app) = yo.app.upgrade() {
                                    app.avisos.mostrar("El resultado ocupa demasiada memoria: se ha dejado de leer. Exporte el resultado completo a un archivo.", TipoAviso::Error);
                                }
                            }
                        }
                    }
                    EventoEjecucion::EsperandoCupo { .. } => {
                        c.esperas.borrow_mut().push(ej.cupo.clone());
                        if let Some(p) = &panel {
                            p.texto_mas.set_text(&format!(
                                "Se han cargado {}: hay más en el servidor.",
                                formato::plural(p.cuadricula.len() as u64, "fila", "filas")
                            ));
                            p.mas.set_reveal_child(true);
                        }
                        if let Some(e) = yo.en_curso.borrow().as_ref() {
                            e.esperando.set(true);
                        }
                        yo.estado.set_text("Esperando: pida más filas o siga trabajando");
                    }
                    EventoEjecucion::FinConjunto { completo, .. } => {
                        if let Some(p) = &panel {
                            p.cuadricula.terminar(!completo);
                            p.mas.set_reveal_child(false);
                            if !completo {
                                p.texto_mas.set_text("Resultado parcial.");
                            }
                            if let Some(g) = p.grafico.borrow().as_ref() {
                                crate::graficos::repintar(g);
                            }
                        }
                    }
                    EventoEjecucion::Mensaje { nivel, texto, .. } => {
                        let (i, cl) = match nivel {
                            NivelMensaje::Error => ("dialog-error-symbolic", "error-texto"),
                            NivelMensaje::Aviso => ("dialog-warning-symbolic", "aviso-texto"),
                            _ => ("dialog-information-symbolic", ""),
                        };
                        yo.mensaje(i, cl, &texto);
                    }
                    EventoEjecucion::FinSentencia(r) => {
                        let n = r.indice + 1;
                        match &r.error {
                            // Cancelar no es un error del servidor.
                            Some(err) if err.mensaje == dbcontroler_motor::ejecucion::MENSAJE_CANCELADA => {
                                yo.mensaje("dialog-information-symbolic", "", &format!("Sentencia {n}: cancelada por el usuario"));
                            }
                            Some(err) => {
                                hubo_error = true;
                                let t = dbcontroler_motor::sql::errores::traducir(c.dialecto(), err, Some(&yo.catalogo()));
                                yo.mensaje("dialog-error-symbolic", "error-texto", &format!("Sentencia {n}: {} — {}", t.titulo, err.mensaje));
                                yo.editor.marcar_error(Some(rango_actual.clone()));
                                yo.mostrar_error(&t, Some(rango_actual.clone()));
                            }
                            None => {
                                let que = match (r.afectadas, r.devueltas) {
                                    (_, d) if d > 0 => formato::plural(d, "fila devuelta", "filas devueltas"),
                                    (Some(a), _) => formato::plural(a, "fila afectada", "filas afectadas"),
                                    _ => "hecho".into(),
                                };
                                yo.mensaje("object-select-symbolic", "ok-texto", &format!("Sentencia {n}: {que} en {}", formato::duracion(r.duracion)));
                            }
                        }
                    }
                    #[allow(unreachable_patterns)]
                    _ => {}
                }
            }
            let fin = ej.fin.await;
            let siguiente = yo.en_curso.borrow().as_ref().and_then(|e| e.siguiente.get());
            yo.terminar_ejecucion();
            if let Some(todo) = siguiente {
                yo.ejecutar(todo);
                return;
            }
            let Some(app) = yo.app.upgrade() else { return };
            match fin {
                Ok(res) => {
                    // Un USE ejecutado en la pestaña cambia la base de la
                    // pestaña (y solo de ella).
                    if res.base.is_some() && res.base != yo.base() && c.motor() != dbcontroler_motor::Motor::Sqlite {
                        yo.poner_base(res.base.clone());
                    }
                    app.poner_transaccion(&c, res.transaccion_abierta);
                    let filas = formato::plural(total_filas, "fila", "filas");
                    let tiempo = formato::duracion(res.duracion);
                    let texto = if res.cancelada {
                        format!("Cancelada tras {tiempo}")
                    } else if hubo_error {
                        format!("Terminada con errores · {tiempo}")
                    } else {
                        format!("{} · {filas} · {tiempo}", formato::plural(res.sentencias.len() as u64, "sentencia", "sentencias"))
                    };
                    yo.estado.set_text(&texto);
                    *yo.ultimo_estado.borrow_mut() = (filas.clone(), tiempo.clone());
                    app.estado.poner_resultado(&filas, &tiempo);
                    if res.cancelada {
                        app.avisos.mostrar("Ejecución cancelada", TipoAviso::Info);
                    }
                    if yo.paneles.borrow().is_empty() {
                        if let Some(i) = yo.abajo.page_num(&yo.pag_mensajes) {
                            yo.abajo.set_current_page(Some(i));
                        }
                    }
                    if res.transaccion_abierta {
                        app.avisos.mostrar("Hay una transacción abierta: confirme o deshaga desde la barra de estado", TipoAviso::Info);
                    }
                }
                Err(dbcontroler_motor::Error::RequiereConfirmacion(m)) => {
                    yo.estado.set_text("Pendiente de confirmar");
                    yo.confirmar(&c, sql, base, vec![m], false);
                }
                Err(e) => {
                    yo.estado.set_text("Error");
                    match e.traducir(c.dialecto(), Some(&yo.catalogo())) {
                        Some(t) => yo.mostrar_error(&t, None),
                        None => app.mostrar_error_motor("No se pudo ejecutar", &e, Some(&c)),
                    }
                }
            }
        });
    }

    fn terminar_ejecucion(&self) {
        self.en_curso.borrow_mut().take();
        self.ejecutar.set_sensitive(true);
        self.cancelar.set_sensitive(false);
        self.rueda.set_visible(false);
    }

    pub fn cancelar(&self) {
        if let Some(e) = self.en_curso.borrow().as_ref() {
            e.cancelacion.cancelar();
            e.cupo.cerrar();
            self.estado.set_text("Cancelando…");
        }
    }

    fn limpiar_resultados(&self) {
        for p in self.paneles.borrow_mut().drain(..) {
            if let Some(i) = self.abajo.page_num(&p.raiz) {
                self.abajo.remove_page(Some(i));
            }
        }
        while let Some(h) = self.mensajes.first_child() {
            self.mensajes.remove(&h);
        }
    }

    fn mensaje(&self, icono: &str, clase: &str, texto: &str) {
        let f = widgets::hbox(8);
        f.append(&widgets::icono(icono, 14));
        let l = widgets::parrafo(texto, &[clase, "monoespacio", "pequeno"]);
        l.set_selectable(true);
        l.set_hexpand(true);
        f.append(&l);
        f.append(&widgets::etiqueta(&chrono::Local::now().format("%H:%M:%S").to_string(), &["tenue", "pequeno"]));
        self.mensajes.append(&f);
    }

    fn nuevo_panel(self: &Rc<Self>, c: &Rc<ConexionUi>, conjunto: usize, columnas: std::sync::Arc<[dbcontroler_motor::Columna]>, sql: String, cupo: Cupo) -> Rc<PanelResultado> {
        let cuadricula = Cuadricula::new(c.dialecto());
        cuadricula.poner_columnas(columnas.clone());
        // INSERT copiados con el nombre de la tabla de origen.
        let origen = columnas.iter().filter_map(|x| x.origen.as_ref()).map(|o| o.tabla.clone()).next();
        *cuadricula.tabla_insert.borrow_mut() = origen;
        let pila = gtk::Stack::new();
        pila.add_named(&cuadricula.raiz, Some("cuadricula"));
        pila.set_vexpand(true);
        let mas = gtk::Revealer::new();
        let barra_mas = widgets::hbox(8);
        barra_mas.add_css_class("caja-info");
        barra_mas.set_margin_start(8);
        barra_mas.set_margin_end(8);
        barra_mas.set_margin_bottom(6);
        let texto_mas = widgets::etiqueta("", &[]);
        texto_mas.set_hexpand(true);
        barra_mas.append(&widgets::icono("dialog-information-symbolic", 16));
        barra_mas.append(&texto_mas);
        let limite = self.limite_filas().max(1000);
        let cargar = widgets::boton(&format!("Cargar {} más", formato::numero(limite)), Some("go-down-symbolic"), "cristal");
        let todo = widgets::boton("Cargar todo", Some("go-bottom-symbolic"), "cristal");
        let exportar_todo = widgets::boton("Exportar todo…", Some("document-save-symbolic"), "cristal");
        barra_mas.append(&cargar);
        barra_mas.append(&todo);
        barra_mas.append(&exportar_todo);
        mas.set_child(Some(&barra_mas));
        let raiz = widgets::vbox(0);
        raiz.append(&pila);
        raiz.append(&mas);
        let p = Rc::new(PanelResultado { raiz, cuadricula: cuadricula.clone(), pila, grafico: RefCell::new(None), mas: mas.clone(), texto_mas });
        {
            let (cupo2, mas2) = (cupo.clone(), mas.clone());
            cargar.connect_clicked(move |_| {
                cupo2.ampliar(Some(limite));
                mas2.set_reveal_child(false);
            });
            let (cupo, mas2) = (cupo.clone(), mas.clone());
            todo.connect_clicked(move |_| {
                cupo.ampliar(None);
                mas2.set_reveal_child(false);
            });
        }
        // Botones propios en la barra de la cuadrícula.
        let grafico = gtk::ToggleButton::new();
        grafico.set_icon_name("x-office-presentation-symbolic");
        grafico.add_css_class("icono");
        grafico.set_tooltip_text(Some("Gráfico del resultado (Ctrl+Mayús+G)"));
        let exportar = widgets::boton_icono("document-save-as-symbolic", "Exportar el resultado completo a un archivo");
        cuadricula.barra.append(&grafico);
        cuadricula.barra.append(&exportar);
        {
            let p2 = Rc::downgrade(&p);
            grafico.connect_toggled(move |b| {
                if let Some(p) = p2.upgrade() {
                    p.mostrar_grafico(b.is_active());
                }
            });
        }
        for b in [&exportar, &exportar_todo] {
            let (a, c2, sql2, base) = (self.app.clone(), c.clone(), sql.clone(), self.base());
            b.connect_clicked(move |_| {
                if let Some(app) = a.upgrade() {
                    crate::pantallas::exportar::abrir_en(&app, &c2, OrigenExportacion::Consulta(sql2.clone()), "resultado", base.clone());
                }
            });
        }
        // Edición si el resultado sale de una sola tabla con clave (de la
        // base de la pestaña).
        crate::pantallas::tabla::preparar_edicion(self.app.clone(), c, &cuadricula, self.base());
        let titulo = gtk::Label::new(Some(&format!("Resultado {}", conjunto + 1)));
        let pos = self.abajo.page_num(&self.pag_mensajes).unwrap_or(0);
        self.abajo.insert_page(&p.raiz, Some(&titulo), Some(pos));
        self.paneles.borrow_mut().push(p.clone());
        p
    }

    // ───────────── Ayuda, explicación y errores ─────────────

    /// El texto ha cambiado: la tarjeta de error se quita y la explicación
    /// se rehace al dejar de escribir (si el panel está a la vista).
    fn ayuda_desfasada(self: &Rc<Self>) {
        match self.contenido_ayuda.get() {
            2 => self.ayuda_inicial(),
            1 => {
                if let Some(t) = self.rehacer_ayuda.borrow_mut().take() {
                    t.remove();
                }
                let yo = Rc::downgrade(self);
                let id = glib::timeout_add_local_once(Duration::from_millis(700), move || {
                    let Some(p) = yo.upgrade() else { return };
                    p.rehacer_ayuda.borrow_mut().take();
                    if p.contenido_ayuda.get() != 1 {
                        return;
                    }
                    if p.revelador_ayuda.reveals_child() {
                        p.explicar();
                    } else {
                        p.ayuda_inicial();
                    }
                });
                *self.rehacer_ayuda.borrow_mut() = Some(id);
            }
            _ => {}
        }
    }

    fn ayuda_inicial(&self) {
        self.contenido_ayuda.set(0);
        widgets::vaciar(&self.ayuda);
        self.ayuda.append(&widgets::etiqueta("AYUDA", &["etiqueta-seccion"]));
        let consejos = [
            ("Ctrl+Intro", "ejecuta la sentencia del cursor o la selección"),
            ("Ctrl+Espacio", "sugiere tablas, columnas y uniones por clave foránea"),
            ("Ctrl+E", "explica en español qué hace la consulta"),
            ("Ctrl+Mayús+E", "muestra el plan de ejecución"),
            ("sel + Tab", "plantilla de SELECT (también ins, upd, del, cte…)"),
            ("Ctrl+Mayús+F", "formatea el SQL"),
        ];
        for (a, t) in consejos {
            let f = widgets::hbox(8);
            let l = widgets::etiqueta(a, &["atajo"]);
            l.set_width_chars(13);
            f.append(&l);
            f.append(&widgets::parrafo(t, &["dim", "pequeno"]));
            self.ayuda.append(&f);
        }
    }

    pub fn explicar(self: &Rc<Self>) {
        let Some((sql, base)) = self.sql_a_ejecutar(false).filter(|(t, _)| !t.trim().is_empty()) else {
            if self.contenido_ayuda.get() != 0 {
                self.ayuda_inicial();
            }
            return;
        };
        let cat = self.conexion.borrow().as_ref().map(|_| self.catalogo());
        let r = explicacion::explicar(self.editor.dialecto(), &sql, cat.as_deref());
        self.contenido_ayuda.set(1);
        widgets::vaciar(&self.ayuda);
        self.ayuda.append(&widgets::etiqueta("QUÉ HACE ESTA CONSULTA", &["etiqueta-seccion"]));
        match r {
            Ok(lista) => {
                for e in lista {
                    let t = widgets::tarjeta(8);
                    let resumen = widgets::parrafo("", &["titulo-tarjeta"]);
                    resumen.set_markup(&negritas(&e.resumen));
                    t.append(&resumen);
                    for (i, paso) in e.pasos.iter().enumerate() {
                        let fila = widgets::hbox(8);
                        fila.add_css_class("paso-explicacion");
                        let num = gtk::Label::new(Some(&(i + 1).to_string()));
                        num.add_css_class("numero-paso");
                        num.set_valign(gtk::Align::Start);
                        fila.append(&num);
                        let l = gtk::Label::new(None);
                        l.set_markup(&negritas(&paso.texto));
                        l.set_wrap(true);
                        l.set_xalign(0.0);
                        l.set_hexpand(true);
                        fila.append(&l);
                        if let Some(r) = paso.rango.clone() {
                            let m = gtk::EventControllerMotion::new();
                            let ed = self.editor.clone();
                            let r2 = base + r.start..base + r.end;
                            m.connect_enter(move |_, _, _| ed.resaltar(Some(r2.clone())));
                            let ed = self.editor.clone();
                            m.connect_leave(move |_| ed.resaltar(None));
                            fila.add_controller(m);
                        }
                        t.append(&fila);
                    }
                    for a in &e.advertencias {
                        t.append(&widgets::caja_mensaje("aviso-importante", "dialog-warning-symbolic", a));
                    }
                    self.ayuda.append(&t);
                }
                self.ayuda.append(&widgets::parrafo("Pase el ratón por cada paso para ver qué parte del SQL lo hace.", &["tenue", "pequeno"]));
            }
            Err(e) => {
                self.ayuda.append(&widgets::caja_mensaje("caja-error", "dialog-error-symbolic", &format!("No se puede explicar: {e}")));
            }
        }
        self.revelador_ayuda.set_reveal_child(true);
    }

    fn mostrar_error(self: &Rc<Self>, t: &ErrorTraducido, rango: Option<Range<usize>>) {
        let Some(app) = self.app.upgrade() else { return };
        if !app.prefs.borrow().ayuda_errores {
            return;
        }
        self.contenido_ayuda.set(2);
        widgets::vaciar(&self.ayuda);
        self.ayuda.append(&widgets::etiqueta("QUÉ HA PASADO", &["etiqueta-seccion"]));
        let tarjeta = widgets::tarjeta(10);
        tarjeta.add_css_class("peligro");
        let icono = match t.categoria {
            CategoriaError::Sintaxis => "format-text-strikethrough-symbolic",
            CategoriaError::ObjetoInexistente => "edit-find-symbolic",
            CategoriaError::Permisos | CategoriaError::Autenticacion => "dialog-password-symbolic",
            CategoriaError::Conexion => "network-offline-symbolic",
            CategoriaError::Bloqueo | CategoriaError::TiempoAgotado => "appointment-soon-symbolic",
            _ => "dialog-error-symbolic",
        };
        let cab = widgets::hbox(10);
        let i = widgets::icono(icono, 22);
        i.add_css_class("error-texto");
        cab.append(&i);
        cab.append(&widgets::parrafo(&t.titulo, &["titulo-tarjeta"]));
        tarjeta.append(&cab);
        tarjeta.append(&widgets::parrafo(&t.explicacion, &[]));
        if let Some(s) = &t.sugerencia {
            tarjeta.append(&widgets::caja_mensaje("caja-ok", "dialog-information-symbolic", s));
        }
        let det = gtk::Expander::new(Some("Mensaje original del servidor"));
        let mut original = t.original.mensaje.clone();
        if let Some(c) = &t.original.sqlstate {
            original.push_str(&format!("\nSQLSTATE {c}"));
        }
        if let Some(c) = t.original.codigo {
            original.push_str(&format!("\nCódigo {c}"));
        }
        if let Some(d) = &t.original.detalle {
            original.push_str(&format!("\n{d}"));
        }
        let o = widgets::parrafo(&original, &["monoespacio", "pequeno", "dim"]);
        o.set_selectable(true);
        det.set_child(Some(&o));
        tarjeta.append(&det);
        let botones = widgets::hbox(6);
        if let Some(r) = rango {
            let b = widgets::boton("Ir a la sentencia", Some("go-jump-symbolic"), "cristal");
            let ed = self.editor.clone();
            b.connect_clicked(move |_| ed.seleccionar(r.clone()));
            botones.append(&b);
        }
        if t.reintentable {
            let b = widgets::boton("Reintentar", Some("view-refresh-symbolic"), "principal");
            let yo = Rc::downgrade(self);
            b.connect_clicked(move |_| {
                if let Some(p) = yo.upgrade() {
                    p.ejecutar(false);
                }
            });
            botones.append(&b);
        }
        tarjeta.append(&botones);
        self.ayuda.append(&tarjeta);
        self.revelador_ayuda.set_reveal_child(true);
    }

    fn mostrar_diagnosticos(self: &Rc<Self>, diags: &[Diagnostico]) {
        widgets::vaciar(&self.barra_diag);
        if diags.is_empty() {
            self.barra_diag.set_visible(false);
            return;
        }
        let mut ordenados: Vec<&Diagnostico> = diags.iter().collect();
        ordenados.sort_by(|a, b| b.severidad.cmp(&a.severidad));
        let d = ordenados[0];
        let (clase, icono) = estilo_severidad(d.severidad);
        let caja = widgets::hbox(8);
        caja.add_css_class("diagnostico");
        caja.add_css_class(clase);
        caja.append(&widgets::icono(icono, 16));
        let msg = gtk::Button::with_label(&d.mensaje);
        msg.add_css_class("plano");
        msg.set_tooltip_text(d.ayuda.as_deref());
        {
            let ed = self.editor.clone();
            let r = d.rango.clone();
            msg.connect_clicked(move |_| ed.seleccionar(r.clone()));
        }
        caja.append(&msg);
        self.barra_diag.append(&caja);
        for a in d.arreglos.iter().take(2) {
            let b = widgets::boton(&a.titulo, Some("starred-symbolic"), "cristal");
            b.add_css_class("pequeno");
            let ed = self.editor.clone();
            let (r, t) = (a.rango.clone(), a.reemplazo.clone());
            b.connect_clicked(move |_| ed.reemplazar(r.clone(), &t));
            self.barra_diag.append(&b);
        }
        self.barra_diag.append(&widgets::relleno());
        if ordenados.len() > 1 {
            let resto = ordenados.len() - 1;
            let lista: Vec<(String, &'static str, Rc<dyn Fn()>)> = ordenados
                .iter()
                .skip(1)
                .take(20)
                .map(|x| {
                    let ed = self.editor.clone();
                    let r = x.rango.clone();
                    (x.mensaje.clone(), estilo_severidad(x.severidad).1, Rc::new(move || ed.seleccionar(r.clone())) as Rc<dyn Fn()>)
                })
                .collect();
            let m = widgets::boton_menu("view-more-symbolic", Some(&format!("{resto} más")), "Otros avisos", lista);
            self.barra_diag.append(&m);
        }
        self.barra_diag.set_visible(true);
    }

    // ───────────── Plan ─────────────

    pub fn plan(self: &Rc<Self>, analizar: bool) {
        self.con_conexion(move |yo, c| {
            let Some((sql, _)) = yo.sql_a_ejecutar(false) else { return };
            let Some(app) = yo.app.upgrade() else { return };
            let modifica = !matches!(validacion::clasificar(c.dialecto(), &sql), ClaseSentencia::Lectura);
            if analizar && modifica {
                let (yo2, c2, sql2) = (yo.clone(), c.clone(), sql.clone());
                widgets::confirmar(
                    app.ventana.upcast_ref(),
                    "Plan con ANALYZE",
                    "Para medir los tiempos reales la sentencia se ejecuta de verdad, dentro de una transacción que se deshace al terminar. Algunos efectos (secuencias, disparadores con efectos externos) no se deshacen.",
                    "Ejecutar y medir",
                    true,
                    move || yo2.pedir_plan(&c2, sql2.clone(), true),
                );
                return;
            }
            yo.pedir_plan(&c, sql, analizar);
        });
    }

    fn pedir_plan(self: &Rc<Self>, c: &Rc<ConexionUi>, sql: String, analizar: bool) {
        let Some(app) = self.app.upgrade() else { return };
        c.cerrar_esperas();
        self.estado.set_text("Calculando el plan…");
        let p = app.servicio.plan(c.id, sql, analizar, self.base());
        let yo = self.clone();
        let c = c.clone();
        glib::spawn_future_local(async move {
            let Some(app) = yo.app.upgrade() else { return };
            match p.await {
                Ok(plan) => {
                    yo.estado.set_text(&format!("Plan{}", if plan.analizado { " con tiempos reales" } else { " estimado" }));
                    if let Some(w) = yo.pagina_plan.borrow_mut().take()
                        && let Some(i) = yo.abajo.page_num(&w)
                    {
                        yo.abajo.remove_page(Some(i));
                    }
                    let v = crate::pantallas::plan::VistaPlan::new(plan);
                    let w: gtk::Widget = v.raiz.clone().upcast();
                    let i = yo.abajo.append_page(&w, Some(&gtk::Label::new(Some("Plan"))));
                    yo.abajo.set_visible(true);
                    yo.abajo.set_current_page(Some(i));
                    *yo.pagina_plan.borrow_mut() = Some(w);
                    *yo.vista_plan.borrow_mut() = Some(v);
                }
                Err(e) => {
                    yo.estado.set_text("No se pudo calcular el plan");
                    match e.traducir(c.dialecto(), Some(&yo.catalogo())) {
                        Some(t) => yo.mostrar_error(&t, None),
                        None => app.mostrar_error_motor("No se pudo calcular el plan", &e, Some(&c)),
                    }
                }
            }
        });
    }

    // ───────────── Otras acciones ─────────────

    fn formatear(&self) {
        if let Some(app) = self.app.upgrade() {
            let op = app.prefs.borrow().opciones_formato();
            self.editor.formatear(&op);
        }
    }

    fn abrir_constructor(self: &Rc<Self>) {
        self.con_conexion(|yo, c| {
            let Some(app) = yo.app.upgrade() else { return };
            let sql = yo.sql_a_ejecutar(false).map(|x| x.0).unwrap_or_default();
            crate::pantallas::constructor::abrir_en(&app, &c, yo.base(), if sql.trim().is_empty() { None } else { Some(sql) });
        });
    }

    /// Muestra el gráfico del primer resultado (capturas y Ctrl+Mayús+G).
    pub fn mostrar_grafico(&self) {
        if let Some(p) = self.paneles.borrow().first() {
            p.mostrar_grafico(true);
        }
    }

    pub fn autocompletar_al_final(&self) {
        let e = self.editor.clone();
        e.autocompletar_al_final();
    }

    fn guardar(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let actual = self.script.borrow().clone();
        let yo = self.clone();
        let guardar = move |nombre: String| {
            let Some(app) = yo.app.upgrade() else { return };
            let scripts = Scripts::en(&app.servicio.rutas().scripts());
            let conexion = yo.conexion.borrow().as_ref().map(|c| c.perfil.id);
            match scripts.guardar_en(&nombre, conexion, yo.base().as_deref(), &yo.editor.texto()) {
                Ok(s) => {
                    *yo.script.borrow_mut() = Some(nombre.clone());
                    yo.modificado.set(false);
                    *yo.titulo.borrow_mut() = s.nombre.clone();
                    app.retitular(&yo.raiz.clone().upcast(), &s.nombre);
                    app.avisos.mostrar(&format!("Guardado en {}", s.ruta.display()), TipoAviso::Ok);
                }
                Err(e) => app.avisos.mostrar(&format!("No se pudo guardar: {e}"), TipoAviso::Error),
            }
        };
        match actual {
            Some(n) => guardar(n),
            None => widgets::pedir_texto(
                app.ventana.upcast_ref(),
                "Guardar el script",
                "Los scripts se guardan en la carpeta de datos de DBcontroler y se pueden abrir desde la búsqueda (Ctrl+K).",
                "consulta",
                "Guardar",
                guardar,
            ),
        }
    }

    fn texto_sesion(&self) -> EntradaSesion {
        EntradaSesion {
            perfil: self.conexion.borrow().as_ref().map(|c| c.perfil.id).or(self.perfil_pendiente.get()),
            base: self.base().or_else(|| self.base_pendiente.borrow().clone()),
            titulo: self.titulo.borrow().clone(),
            texto: self.editor.texto(),
        }
    }
}

impl PanelResultado {
    fn mostrar_grafico(&self, si: bool) {
        if si {
            if self.grafico.borrow().is_none() {
                let g = Grafico::new(self.cuadricula.datos_compartidos());
                self.pila.add_named(&g.raiz, Some("grafico"));
                *self.grafico.borrow_mut() = Some(g);
            }
            if let Some(g) = self.grafico.borrow().as_ref() {
                g.preparar();
            }
            self.pila.set_visible_child_name("grafico");
        } else {
            self.pila.set_visible_child_name("cuadricula");
        }
    }
}

impl Pestana for PestanaEditor {
    fn raiz(&self) -> gtk::Widget {
        self.raiz.clone().upcast()
    }
    fn titulo(&self) -> String {
        self.titulo.borrow().clone()
    }
    fn icono(&self) -> &'static str {
        "text-x-script-symbolic"
    }
    fn conexion(&self) -> Option<IdConexion> {
        self.conexion.borrow().as_ref().map(|c| c.id)
    }
    fn base(&self) -> Option<String> {
        self.base.borrow().clone()
    }
    fn accion(&self, nombre: &str) -> bool {
        // Las acciones necesitan `Rc<Self>`: se busca en la lista de la app.
        let Some(app) = self.app.upgrade() else { return false };
        let Some(p) = app.pestana_como::<PestanaEditor>(&self.raiz.clone().upcast()) else { return false };
        match nombre {
            "ejecutar" => p.ejecutar(false),
            "ejecutar-script" => p.ejecutar(true),
            "cancelar" => p.cancelar(),
            "plan" => p.plan(false),
            "plan-analizar" => p.plan(true),
            "explicar" => p.explicar(),
            "formatear" => p.formatear(),
            "comentar" => p.editor.comentar(),
            "guardar" => p.guardar(),
            "autocompletar" => p.editor.autocompletar(),
            "graficos" => p.mostrar_grafico(),
            "panel-inferior" => {
                let v = !p.abajo.is_visible();
                p.abajo.set_visible(v);
                app.cambiar_prefs(|x| x.panel_inferior_visible = v);
            }
            "historial" => {
                p.abajo.set_visible(true);
                if let Some(n) = (0..p.abajo.n_pages()).find(|&i| {
                    p.abajo.nth_page(Some(i)).and_then(|w| p.abajo.tab_label_text(&w)).as_deref() == Some("Historial")
                }) {
                    p.abajo.set_current_page(Some(n));
                }
            }
            "constructor" => p.abrir_constructor(),
            _ => return false,
        }
        true
    }
    fn al_activar(&self) {
        self.rellenar_conexiones();
        self.rellenar_bases();
        if self.conexion.borrow().is_some() {
            self.editor.poner_catalogo(self.catalogo());
        }
        if let Some(app) = self.app.upgrade() {
            let (f, t) = self.ultimo_estado.borrow().clone();
            app.estado.poner_resultado(&f, &t);
            let p = app.prefs.borrow();
            *self.editor.atajos.borrow_mut() = p.atajos.clone();
            self.editor.autocompletado_auto.set(p.autocompletado_auto);
            self.editor.alias_automaticos.set(p.alias_automaticos);
            self.editor.mayusculas.set(p.palabras_mayusculas);
            *self.editor.opciones_validacion.borrow_mut() = p.opciones_validacion();
        }
    }
    fn al_cerrar(&self) {
        self.cancelar();
        if let Some(c) = self.conexion.borrow().as_ref() {
            c.cerrar_esperas();
        }
    }
    fn como_any(&self) -> &dyn Any {
        self
    }
}

/// `**negrita**` y `` `código` `` de la explicación a marcado de Pango.
fn negritas(t: &str) -> String {
    let mut r = String::new();
    for (i, trozo) in t.split("**").enumerate() {
        let mut tramo = String::new();
        for (j, c) in trozo.split('`').enumerate() {
            if j % 2 == 1 {
                tramo.push_str(&format!("<tt>{}</tt>", formato::escapar(c)));
            } else {
                tramo.push_str(&formato::escapar(c));
            }
        }
        if i % 2 == 1 {
            r.push_str(&format!("<b>{tramo}</b>"));
        } else {
            r.push_str(&tramo);
        }
    }
    r
}

/// Objeto que destruye una sentencia peligrosa (para pedir que se escriba).
pub fn objeto_afectado(d: dbcontroler_motor::Dialecto, sql: &str) -> Option<String> {
    let toks: Vec<_> = lexico::tokenizar_tolerante(d, sql).into_iter().filter(|t| !t.es_relleno()).collect();
    for (i, t) in toks.iter().enumerate() {
        // `DELETE dbo.X` y `MERGE INTO X` (T-SQL) no llevan FROM.
        let sin_from = (t.es("DELETE") && !toks.get(i + 1).is_some_and(|x| x.es("FROM"))) || t.es("INTO") && i > 0 && toks[i - 1].es("MERGE");
        if sin_from || t.es("TABLE") || t.es("FROM") || t.es("UPDATE") || t.es("TRUNCATE") || t.es("DATABASE") || t.es("SCHEMA") {
            let mut j = i + 1;
            while j < toks.len() && (toks[j].es("IF") || toks[j].es("EXISTS") || toks[j].es("ONLY") || toks[j].es("TABLE")) {
                j += 1;
            }
            // Nombre calificado: se queda la última parte.
            let mut nombre = None;
            while j < toks.len() {
                match toks[j].clase {
                    lexico::ClaseToken::Identificador | lexico::ClaseToken::IdentificadorCitado | lexico::ClaseToken::PalabraClave => {
                        nombre = Some(toks[j].valor.clone())
                    }
                    _ => break,
                }
                if toks.get(j + 1).is_some_and(|x| x.es_signo(".")) {
                    j += 2;
                } else {
                    break;
                }
            }
            if nombre.is_some() {
                return nombre;
            }
        }
    }
    None
}

// ───────────── Sesión del editor ─────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EntradaSesion {
    perfil: Option<Uuid>,
    /// Base de la pestaña (se vuelve a poner al conectar).
    #[serde(default)]
    base: Option<String>,
    titulo: String,
    texto: String,
}

fn ruta_sesion(app: &App) -> PathBuf {
    app.servicio.rutas().editor().join("sesion.json")
}

/// Guarda las pestañas de editor abiertas para la próxima vez.
pub fn guardar_sesion(app: &App) {
    let entradas: Vec<EntradaSesion> = app
        .pestanas()
        .iter()
        .filter_map(|p| p.como_any().downcast_ref::<PestanaEditor>().map(|e| e.texto_sesion()))
        .filter(|e| !e.texto.trim().is_empty())
        .collect();
    if let Ok(json) = serde_json::to_vec_pretty(&entradas) {
        let _ = dbcontroler_motor::rutas::escribir_atomico(&ruta_sesion(app), &json);
    }
}

/// Vuelve a abrir las pestañas de la sesión anterior (sin conectar).
pub fn restaurar_sesion(app: &Rc<App>) {
    let Ok(b) = std::fs::read(ruta_sesion(app)) else { return };
    let Ok(entradas) = serde_json::from_slice::<Vec<EntradaSesion>>(&b) else { return };
    for e in entradas.into_iter().take(20) {
        let p = PestanaEditor::new(app, None, None, &e.texto, &e.titulo);
        p.perfil_pendiente.set(e.perfil);
        *p.base_pendiente.borrow_mut() = e.base;
        app.anadir_pestana(p);
    }
    app.mostrar_inicio();
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbcontroler_motor::Dialecto;

    #[test]
    fn objeto_de_sentencias_peligrosas() {
        assert_eq!(objeto_afectado(Dialecto::Postgres, "DROP TABLE IF EXISTS ventas.pedidos").as_deref(), Some("pedidos"));
        assert_eq!(objeto_afectado(Dialecto::MySql, "DELETE FROM clientes").as_deref(), Some("clientes"));
        assert_eq!(objeto_afectado(Dialecto::Sqlite, "UPDATE \"líneas\" SET x = 1").as_deref(), Some("líneas"));
        assert_eq!(objeto_afectado(Dialecto::Postgres, "SELECT 1"), None);
        assert_eq!(objeto_afectado(Dialecto::SqlServer, "DELETE CONTABILIDAD.dbo.Cola_Envios WHERE id < 100").as_deref(), Some("Cola_Envios"));
        assert_eq!(objeto_afectado(Dialecto::SqlServer, "TRUNCATE TABLE [CONTABILIDAD].[dbo].[Log]").as_deref(), Some("Log"));
        assert_eq!(objeto_afectado(Dialecto::SqlServer, "MERGE INTO dbo.Destino d USING x ON 1 = 1").as_deref(), Some("Destino"));
    }

    #[test]
    fn marcado_de_negritas() {
        assert_eq!(negritas("Lee **clientes** & más"), "Lee <b>clientes</b> &amp; más");
        assert_eq!(negritas("de `p.total` en **pedidos**"), "de <tt>p.total</tt> en <b>pedidos</b>");
    }
}
