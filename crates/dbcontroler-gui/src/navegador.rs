//! Navegador lateral: árbol perezoso de conexiones y objetos
//! (`GtkListView` + `GtkTreeListModel`). Cada nivel se pide al motor al
//! desplegarlo: conexión → bases o esquemas → carpetas por tipo (con su
//! número de objetos) → objetos → columnas. Tiene filtro incremental,
//! menús contextuales y se pueden arrastrar las tablas al editor o al
//! constructor visual.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use dbcontroler_motor::Motor;
use dbcontroler_motor::fachada::OrigenExportacion;
use dbcontroler_motor::introspeccion::{Ambito, ObjetoResumen, RefObjeto, TipoObjeto};
use dbcontroler_motor::resultado::normalizar;
use gtk4 as gtk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use uuid::Uuid;

use crate::app::{App, ConexionUi};
use crate::formato;
use crate::pantallas;
use crate::widgets::{self, TipoAviso};

/// Qué representa un nodo.
#[derive(Debug, Clone)]
pub enum TipoNodo {
    Perfil,
    Base(String),
    Esquema { base: Option<String>, esquema: String },
    /// Carpeta de un tipo de objetos de un ámbito (base y esquema).
    Carpeta { tipo: TipoObjeto, objetos: Vec<ObjetoResumen>, ambito: Ambito },
    Objeto(ObjetoResumen),
    Columna { tipo: String, pk: bool, fk: Option<String> },
    Mensaje { error: bool },
}

#[derive(Debug, Clone)]
pub struct DatosNodo {
    pub tipo: TipoNodo,
    pub perfil: Uuid,
    pub etiqueta: String,
    pub extra: String,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct NodoArbol {
        pub datos: RefCell<Option<DatosNodo>>,
        pub hijos: RefCell<Option<gio::ListStore>>,
        pub cargado: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for NodoArbol {
        const NAME: &'static str = "DbcNodoArbol";
        type Type = super::NodoArbol;
    }

    impl ObjectImpl for NodoArbol {}
}

glib::wrapper! {
    pub struct NodoArbol(ObjectSubclass<imp::NodoArbol>);
}

impl NodoArbol {
    fn new(d: DatosNodo) -> NodoArbol {
        let n: NodoArbol = glib::Object::new();
        *n.imp().datos.borrow_mut() = Some(d);
        n
    }

    pub fn datos(&self) -> DatosNodo {
        self.imp().datos.borrow().clone().expect("nodo con datos")
    }

    fn expandible(&self) -> bool {
        match self.datos().tipo {
            TipoNodo::Perfil | TipoNodo::Base(_) | TipoNodo::Esquema { .. } | TipoNodo::Carpeta { .. } => true,
            TipoNodo::Objeto(o) => matches!(o.objeto.tipo, TipoObjeto::Tabla | TipoObjeto::Vista | TipoObjeto::VistaMaterializada | TipoObjeto::TablaExterna),
            _ => false,
        }
    }

    fn hijos(&self) -> gio::ListStore {
        let mut h = self.imp().hijos.borrow_mut();
        if h.is_none() {
            let s = gio::ListStore::new::<NodoArbol>();
            let d = self.datos();
            match &d.tipo {
                // Las carpetas ya traen sus objetos.
                TipoNodo::Carpeta { objetos, .. } => {
                    for o in objetos {
                        s.append(&NodoArbol::new(nodo_objeto(d.perfil, o)));
                    }
                    self.imp().cargado.set(true);
                }
                _ => s.append(&NodoArbol::new(mensaje(d.perfil, "Cargando…", false))),
            }
            *h = Some(s);
        }
        h.clone().expect("recién creado")
    }

    fn poner_hijos(&self, nodos: Vec<DatosNodo>) {
        let s = self.hijos();
        let nuevos: Vec<glib::Object> = nodos.into_iter().map(|d| NodoArbol::new(d).upcast()).collect();
        s.splice(0, s.n_items(), &nuevos);
    }
}

fn mensaje(perfil: Uuid, texto: &str, error: bool) -> DatosNodo {
    DatosNodo { tipo: TipoNodo::Mensaje { error }, perfil, etiqueta: texto.into(), extra: String::new() }
}

fn nodo_objeto(perfil: Uuid, o: &ObjetoResumen) -> DatosNodo {
    let mut extra = Vec::new();
    if let Some(f) = o.filas_aprox {
        extra.push(format!("~{}", formato::compacto(f as f64)));
    }
    if let Some(b) = o.tamano_bytes {
        extra.push(formato::tamano(b));
    }
    if let Some(t) = &o.tabla {
        extra.push(format!("en {t}"));
    }
    DatosNodo { tipo: TipoNodo::Objeto(o.clone()), perfil, etiqueta: o.objeto.nombre.clone(), extra: extra.join(" · ") }
}

/// Tipos que se piden por motor.
fn tipos_de(m: Motor) -> Vec<TipoObjeto> {
    use TipoObjeto::*;
    match m {
        Motor::Sqlite => vec![Tabla, Vista, Disparador, Indice],
        Motor::Postgres => vec![Tabla, Vista, VistaMaterializada, TablaExterna, Funcion, Procedimiento, Disparador, Secuencia, Tipo],
        Motor::MySql | Motor::MariaDb => vec![Tabla, Vista, Funcion, Procedimiento, Disparador, Evento],
        Motor::SqlServer => vec![Tabla, Vista, Funcion, Procedimiento, Disparador, Secuencia, Sinonimo],
    }
}

fn icono_tipo(t: TipoObjeto) -> (&'static str, &'static str) {
    match t {
        TipoObjeto::Tabla | TipoObjeto::TablaExterna => ("view-grid-symbolic", "tabla"),
        TipoObjeto::Vista | TipoObjeto::VistaMaterializada => ("view-reveal-symbolic", "vista"),
        TipoObjeto::Procedimiento | TipoObjeto::Funcion => ("system-run-symbolic", "rutina"),
        TipoObjeto::Disparador | TipoObjeto::Evento => ("alarm-symbolic", "rutina"),
        TipoObjeto::Secuencia => ("view-sort-ascending-symbolic", "rutina"),
        TipoObjeto::Indice => ("format-justify-left-symbolic", "columna"),
        _ => ("text-x-generic-symbolic", "columna"),
    }
}

/// Navegador lateral.
pub struct Navegador {
    pub raiz: gtk::Box,
    app: std::rc::Weak<App>,
    raices: gio::ListStore,
    arbol: gtk::TreeListModel,
    filtro: gtk::CustomFilter,
    texto: Rc<RefCell<String>>,
    lista: gtk::ListView,
}

impl Navegador {
    pub fn new(app: &Rc<App>) -> Rc<Navegador> {
        let raices = gio::ListStore::new::<NodoArbol>();
        let arbol = gtk::TreeListModel::new(raices.clone(), false, false, |o| {
            let n = o.downcast_ref::<NodoArbol>()?;
            if n.expandible() { Some(n.hijos().upcast()) } else { None }
        });
        let texto = Rc::new(RefCell::new(String::new()));
        let t2 = texto.clone();
        let filtro = gtk::CustomFilter::new(move |o| {
            let t = t2.borrow();
            if t.is_empty() {
                return true;
            }
            let Some(fila) = o.downcast_ref::<gtk::TreeListRow>() else { return true };
            let Some(n) = fila.item().and_downcast::<NodoArbol>() else { return true };
            match n.datos().tipo {
                TipoNodo::Objeto(_) | TipoNodo::Columna { .. } => normalizar(&n.datos().etiqueta).contains(t.as_str()),
                _ => true,
            }
        });
        let filtrado = gtk::FilterListModel::new(Some(arbol.clone()), Some(filtro.clone()));
        let seleccion = gtk::SingleSelection::new(Some(filtrado));
        let fabrica = gtk::SignalListItemFactory::new();
        let lista = gtk::ListView::new(Some(seleccion), Some(fabrica.clone()));
        lista.add_css_class("arbol");
        lista.set_single_click_activate(false);

        let raiz = widgets::vbox(4);
        let cab = widgets::hbox(6);
        cab.set_margin_start(8);
        cab.set_margin_end(4);
        cab.append(&widgets::etiqueta("CONEXIONES", &["etiqueta-seccion"]));
        cab.append(&widgets::relleno());
        let nueva = widgets::boton_icono("list-add-symbolic", "Conexión nueva (Ctrl+Mayús+N)");
        nueva.set_action_name(Some("win.nueva-conexion"));
        let refrescar = widgets::boton_icono("view-refresh-symbolic", "Refrescar (F5)");
        cab.append(&nueva);
        cab.append(&refrescar);
        raiz.append(&cab);
        let buscar = gtk::SearchEntry::new();
        buscar.set_placeholder_text(Some("Filtrar objetos…"));
        raiz.append(&buscar);
        let s = gtk::ScrolledWindow::new();
        s.set_child(Some(&lista));
        s.set_vexpand(true);
        s.set_hscrollbar_policy(gtk::PolicyType::Never);
        raiz.append(&s);
        raiz.set_size_request(260, -1);

        let nav = Rc::new(Navegador { raiz, app: Rc::downgrade(app), raices, arbol, filtro, texto, lista });
        nav.conectar(&fabrica, &buscar, &refrescar);
        nav
    }

    fn conectar(self: &Rc<Self>, fabrica: &gtk::SignalListItemFactory, buscar: &gtk::SearchEntry, refrescar: &gtk::Button) {
        let yo = Rc::downgrade(self);
        fabrica.connect_setup(move |_, o| {
            let Some(li) = o.downcast_ref::<gtk::ListItem>() else { return };
            let exp = gtk::TreeExpander::new();
            exp.set_indent_for_icon(true);
            let fila = widgets::hbox(7);
            let icono = gtk::Image::new();
            icono.add_css_class("nodo-icono");
            let etiqueta = gtk::Label::new(None);
            etiqueta.set_xalign(0.0);
            etiqueta.set_ellipsize(gtk::pango::EllipsizeMode::End);
            etiqueta.set_hexpand(true);
            let extra = gtk::Label::new(None);
            extra.add_css_class("nodo-extra");
            extra.set_ellipsize(gtk::pango::EllipsizeMode::End);
            extra.set_max_width_chars(14);
            fila.append(&icono);
            fila.append(&etiqueta);
            fila.append(&extra);
            exp.set_child(Some(&fila));
            li.set_child(Some(&exp));
            // Menú contextual.
            let clic = gtk::GestureClick::new();
            clic.set_button(3);
            let li_d = li.downgrade();
            let yo2 = yo.clone();
            let exp2 = exp.clone();
            clic.connect_pressed(move |_, _, x, y| {
                let (Some(nav), Some(li)) = (yo2.upgrade(), li_d.upgrade()) else { return };
                if let Some(n) = li.item().and_downcast::<gtk::TreeListRow>().and_then(|r| r.item()).and_downcast::<NodoArbol>() {
                    nav.menu(&exp2, &n, x, y);
                }
            });
            exp.add_controller(clic);
            // Arrastrar el nombre al editor o al constructor.
            let arrastre = gtk::DragSource::new();
            arrastre.set_actions(gtk::gdk::DragAction::COPY);
            let li_d = li.downgrade();
            let yo2 = yo.clone();
            arrastre.connect_prepare(move |_, _, _| {
                let (Some(nav), Some(li)) = (yo2.upgrade(), li_d.upgrade()) else { return None };
                let n = li.item().and_downcast::<gtk::TreeListRow>().and_then(|r| r.item()).and_downcast::<NodoArbol>()?;
                let d = n.datos();
                let texto = match &d.tipo {
                    TipoNodo::Objeto(o) => {
                        let app = nav.app.upgrade()?;
                        let dialecto = app.perfil(d.perfil).map(|p| p.motor.dialecto()).unwrap_or(dbcontroler_motor::Dialecto::Postgres);
                        // Con la base (SQL Server): soltado en un editor o en
                        // el constructor de otra base, sigue siendo esta tabla.
                        o.objeto.sql(dialecto)
                    }
                    TipoNodo::Columna { .. } => d.etiqueta.clone(),
                    _ => return None,
                };
                Some(gtk::gdk::ContentProvider::for_value(&texto.to_value()))
            });
            exp.add_controller(arrastre);
        });
        fabrica.connect_bind(|_, o| {
            let Some(li) = o.downcast_ref::<gtk::ListItem>() else { return };
            let Some(fila) = li.item().and_downcast::<gtk::TreeListRow>() else { return };
            let Some(exp) = li.child().and_downcast::<gtk::TreeExpander>() else { return };
            exp.set_list_row(Some(&fila));
            let Some(n) = fila.item().and_downcast::<NodoArbol>() else { return };
            let Some(caja) = exp.child() else { return };
            let icono = caja.first_child().and_downcast::<gtk::Image>();
            let etiqueta = icono.as_ref().and_then(|i| i.next_sibling()).and_downcast::<gtk::Label>();
            let extra = etiqueta.as_ref().and_then(|e| e.next_sibling()).and_downcast::<gtk::Label>();
            let (Some(icono), Some(etiqueta), Some(extra)) = (icono, etiqueta, extra) else { return };
            let d = n.datos();
            etiqueta.set_text(&d.etiqueta);
            extra.set_text(&d.extra);
            etiqueta.set_css_classes(&[]);
            icono.set_css_classes(&["nodo-icono"]);
            icono.set_paintable(None::<&gtk::gdk::Paintable>);
            match &d.tipo {
                TipoNodo::Perfil => {
                    etiqueta.add_css_class("nodo-conexion");
                    icono.set_icon_name(Some("network-server-symbolic"));
                }
                TipoNodo::Base(_) => icono.set_icon_name(Some("drive-harddisk-symbolic")),
                TipoNodo::Esquema { .. } => icono.set_icon_name(Some("folder-symbolic")),
                TipoNodo::Carpeta { tipo, .. } => {
                    icono.set_icon_name(Some(icono_tipo(*tipo).0));
                    icono.add_css_class("carpeta");
                }
                TipoNodo::Objeto(o) => {
                    let (i, c) = icono_tipo(o.objeto.tipo);
                    icono.set_icon_name(Some(i));
                    icono.add_css_class(c);
                }
                TipoNodo::Columna { pk, fk, .. } => {
                    if *pk {
                        icono.set_icon_name(Some("dialog-password-symbolic"));
                        icono.add_css_class("clave");
                    } else if fk.is_some() {
                        icono.set_icon_name(Some("insert-link-symbolic"));
                        icono.add_css_class("clave");
                    } else {
                        icono.set_icon_name(Some("format-text-plain-symbolic"));
                        icono.add_css_class("columna");
                    }
                }
                TipoNodo::Mensaje { error } => {
                    icono.set_icon_name(Some(if *error { "dialog-error-symbolic" } else { "content-loading-symbolic" }));
                    etiqueta.add_css_class(if *error { "nodo-error" } else { "nodo-cargando" });
                }
            }
            exp.set_tooltip_text(match &d.tipo {
                TipoNodo::Objeto(o) => o.comentario.as_deref(),
                _ => None,
            });
        });
        // Al desplegar un nodo se cargan sus hijos.
        let yo = Rc::downgrade(self);
        self.arbol.connect_items_changed(move |m, pos, _, anadidos| {
            if anadidos == 0 || pos == 0 {
                return;
            }
            let Some(nav) = yo.upgrade() else { return };
            if let Some(fila) = m.row(pos - 1)
                && fila.is_expanded()
                && let Some(n) = fila.item().and_downcast::<NodoArbol>()
                && !n.imp().cargado.get()
            {
                n.imp().cargado.set(true);
                let nav2 = nav.clone();
                glib::idle_add_local_once(move || nav2.cargar(&n));
            }
        });
        // Menú contextual con el teclado: tecla Menú o Mayús+F10 sobre la
        // fila elegida.
        let yo = Rc::downgrade(self);
        let teclas = gtk::EventControllerKey::new();
        teclas.connect_key_pressed(move |_, tecla, _, m| {
            let es_menu = tecla == gtk::gdk::Key::Menu || (tecla == gtk::gdk::Key::F10 && m.contains(gtk::gdk::ModifierType::SHIFT_MASK));
            if !es_menu {
                return glib::Propagation::Proceed;
            }
            let Some(nav) = yo.upgrade() else { return glib::Propagation::Proceed };
            let Some(n) = nav
                .lista
                .model()
                .and_downcast::<gtk::SingleSelection>()
                .and_then(|s| s.selected_item())
                .and_downcast::<gtk::TreeListRow>()
                .and_then(|r| r.item())
                .and_downcast::<NodoArbol>()
            else {
                return glib::Propagation::Proceed;
            };
            // El expansor de la fila con el foco sirve de ancla.
            let mut w = nav.lista.root().and_then(|r| r.focus());
            let mut ancla = None;
            while let Some(x) = w {
                if let Some(e) = x.downcast_ref::<gtk::TreeExpander>() {
                    ancla = Some(e.clone());
                    break;
                }
                w = x.first_child();
            }
            match ancla {
                Some(e) => {
                    let (ancho, alto) = (f64::from(e.width()), f64::from(e.height()));
                    nav.menu(&e, &n, ancho / 3.0, alto / 2.0);
                    glib::Propagation::Stop
                }
                None => glib::Propagation::Proceed,
            }
        });
        self.lista.add_controller(teclas);
        // Doble clic o Intro.
        let yo = Rc::downgrade(self);
        self.lista.connect_activate(move |l, pos| {
            let Some(nav) = yo.upgrade() else { return };
            let Some(fila) = l.model().and_then(|m| m.item(pos)).and_downcast::<gtk::TreeListRow>() else { return };
            let Some(n) = fila.item().and_downcast::<NodoArbol>() else { return };
            nav.activar(&n, &fila);
        });
        let yo = Rc::downgrade(self);
        buscar.connect_search_changed(move |b| {
            if let Some(nav) = yo.upgrade() {
                *nav.texto.borrow_mut() = normalizar(b.text().trim());
                nav.filtro.changed(gtk::FilterChange::Different);
            }
        });
        let yo = Rc::downgrade(self);
        refrescar.connect_clicked(move |_| {
            if let Some(nav) = yo.upgrade() {
                nav.refrescar();
            }
        });
    }

    // ───────────── Carga ─────────────

    fn cargar(self: &Rc<Self>, n: &NodoArbol) {
        let Some(app) = self.app.upgrade() else { return };
        let d = n.datos();
        let n = n.clone();
        let perfil = d.perfil;
        match d.tipo {
            TipoNodo::Perfil => {
                let nav = self.clone();
                app.con_conexion(perfil, move |c| nav.cargar_perfil(&n, &c));
            }
            TipoNodo::Base(b) => {
                let Some(c) = app.conexion_de(perfil) else { return };
                let p = app.servicio.esquemas(c.id, Some(b.clone()));
                glib::spawn_future_local(async move {
                    match p.await {
                        Ok(lista) => {
                            let visibles = filtrar_esquemas(&c, lista.into_iter().map(|e| (e.nombre, e.es_sistema)).collect());
                            n.poner_hijos(
                                visibles
                                    .into_iter()
                                    .map(|e| DatosNodo {
                                        tipo: TipoNodo::Esquema { base: Some(b.clone()), esquema: e.clone() },
                                        perfil,
                                        etiqueta: e,
                                        extra: String::new(),
                                    })
                                    .collect(),
                            );
                        }
                        Err(e) => n.poner_hijos(vec![mensaje(perfil, &e.to_string(), true)]),
                    }
                });
            }
            TipoNodo::Esquema { base, esquema } => {
                let Some(c) = app.conexion_de(perfil) else { return };
                self.cargar_objetos(&n, &c, Ambito::Esquema { base, esquema });
            }
            TipoNodo::Objeto(o) => {
                let Some(c) = app.conexion_de(perfil) else { return };
                let p = app.servicio.detalle_tabla(c.id, o.objeto.clone());
                glib::spawn_future_local(async move {
                    match p.await {
                        Ok(det) => {
                            let pk = det.clave_primaria.map(|p| p.columnas).unwrap_or_default();
                            let hijos = det
                                .columnas
                                .iter()
                                .map(|col| {
                                    let fk = det.foraneas.iter().find(|f| f.columnas.contains(&col.nombre)).map(|f| f.destino.nombre.clone());
                                    let mut extra = col.tipo_servidor.clone();
                                    if let Some(f) = &fk {
                                        extra = format!("{extra} → {f}");
                                    }
                                    DatosNodo {
                                        tipo: TipoNodo::Columna { tipo: col.tipo_servidor.clone(), pk: pk.contains(&col.nombre), fk },
                                        perfil,
                                        etiqueta: col.nombre.clone(),
                                        extra,
                                    }
                                })
                                .collect();
                            n.poner_hijos(hijos);
                        }
                        Err(e) => n.poner_hijos(vec![mensaje(perfil, &e.to_string(), true)]),
                    }
                });
            }
            _ => {}
        }
    }

    fn cargar_perfil(self: &Rc<Self>, n: &NodoArbol, c: &Rc<ConexionUi>) {
        let Some(app) = self.app.upgrade() else { return };
        let perfil = c.perfil.id;
        let n = n.clone();
        match c.motor() {
            Motor::SqlServer => {
                let p = app.servicio.bases_de_datos(c.id);
                let c = c.clone();
                glib::spawn_future_local(async move {
                    match p.await {
                        Ok(bases) => {
                            let visibles = filtrar_esquemas(&c, bases.into_iter().filter(|b| b.accesible).map(|b| (b.nombre, b.es_sistema)).collect());
                            // La base de la conexión (la que tienen las
                            // pestañas nuevas) se marca.
                            let actual = c.base_trabajo();
                            n.poner_hijos(
                                visibles
                                    .into_iter()
                                    .map(|b| DatosNodo {
                                        extra: if actual.as_deref() == Some(b.as_str()) { "actual".into() } else { String::new() },
                                        tipo: TipoNodo::Base(b.clone()),
                                        perfil,
                                        etiqueta: b,
                                    })
                                    .collect(),
                            );
                        }
                        Err(e) => n.poner_hijos(vec![mensaje(perfil, &e.to_string(), true)]),
                    }
                });
            }
            _ => {
                let p = app.servicio.esquemas(c.id, None);
                let c = c.clone();
                let nav = self.clone();
                glib::spawn_future_local(async move {
                    match p.await {
                        Ok(lista) => {
                            let visibles = filtrar_esquemas(&c, lista.into_iter().map(|e| (e.nombre, e.es_sistema)).collect());
                            if c.motor() == Motor::Sqlite && visibles.len() == 1 {
                                // Una sola base: las carpetas directamente.
                                nav.cargar_objetos(&n, &c, Ambito::Esquema { base: None, esquema: visibles[0].clone() });
                                return;
                            }
                            // MySQL y MariaDB: la base de la conexión es un
                            // «esquema» del árbol.
                            let base = c.base_trabajo();
                            n.poner_hijos(
                                visibles
                                    .into_iter()
                                    .map(|e| {
                                        let actual = base.as_deref() == Some(e.as_str());
                                        DatosNodo {
                                            tipo: TipoNodo::Esquema { base: None, esquema: e.clone() },
                                            perfil,
                                            etiqueta: e,
                                            extra: if actual { "actual".into() } else { String::new() },
                                        }
                                    })
                                    .collect(),
                            );
                        }
                        Err(e) => n.poner_hijos(vec![mensaje(perfil, &e.to_string(), true)]),
                    }
                });
            }
        }
    }

    fn cargar_objetos(self: &Rc<Self>, n: &NodoArbol, c: &Rc<ConexionUi>, ambito: Ambito) {
        let Some(app) = self.app.upgrade() else { return };
        let perfil = c.perfil.id;
        let p = app.servicio.objetos(c.id, ambito.clone(), tipos_de(c.motor()));
        let n = n.clone();
        glib::spawn_future_local(async move {
            match p.await {
                Ok(objetos) => {
                    let mut grupos: std::collections::BTreeMap<TipoObjeto, Vec<ObjetoResumen>> = Default::default();
                    for o in objetos {
                        grupos.entry(o.objeto.tipo).or_default().push(o);
                    }
                    if grupos.is_empty() {
                        n.poner_hijos(vec![mensaje(perfil, "Sin objetos", false)]);
                        return;
                    }
                    n.poner_hijos(
                        grupos
                            .into_iter()
                            .map(|(tipo, mut objetos)| {
                                objetos.sort_by(|a, b| dbcontroler_motor::valor::comparar_natural(&a.objeto.nombre, &b.objeto.nombre));
                                DatosNodo {
                                    etiqueta: tipo.plural().to_string(),
                                    extra: formato::numero(objetos.len() as u64),
                                    tipo: TipoNodo::Carpeta { tipo, objetos, ambito: ambito.clone() },
                                    perfil,
                                }
                            })
                            .collect(),
                    );
                }
                Err(e) => n.poner_hijos(vec![mensaje(perfil, &e.to_string(), true)]),
            }
        });
    }

    // ───────────── Cambios desde fuera ─────────────

    /// Vuelve a crear la raíz con los perfiles.
    pub fn refrescar_perfiles(&self) {
        let Some(app) = self.app.upgrade() else { return };
        let mut perfiles = app.perfiles.borrow().clone();
        perfiles.sort_by(|a, b| (a.carpeta.as_str(), a.nombre.as_str()).cmp(&(b.carpeta.as_str(), b.nombre.as_str())));
        let nodos: Vec<glib::Object> = perfiles
            .iter()
            .map(|p| {
                let abierta = app.conexion_de(p.id).is_some();
                let mut extra = p.motor.nombre().to_string();
                if abierta {
                    extra = format!("● {extra}");
                }
                NodoArbol::new(DatosNodo { tipo: TipoNodo::Perfil, perfil: p.id, etiqueta: p.nombre.clone(), extra }).upcast()
            })
            .collect();
        self.raices.splice(0, self.raices.n_items(), &nodos);
    }

    /// Refresca el árbol entero (y los catálogos).
    pub fn refrescar(&self) {
        if let Some(app) = self.app.upgrade() {
            for c in app.conexiones.borrow().values() {
                app.cargar_catalogo(c);
            }
        }
        self.refrescar_perfiles();
    }

    pub fn conexion_abierta(&self, _c: &ConexionUi) {
        self.marcar(_c.perfil.id, true);
    }

    pub fn conexion_cerrada(&self, perfil: Uuid) {
        self.marcar(perfil, false);
        // Los hijos se descartan: se cargarán de nuevo al desplegar.
        for i in 0..self.raices.n_items() {
            if let Some(n) = self.raices.item(i).and_downcast::<NodoArbol>()
                && n.datos().perfil == perfil
            {
                let d = n.datos();
                self.raices.splice(i, 1, &[NodoArbol::new(d).upcast::<glib::Object>()]);
            }
        }
    }

    pub fn conexion_fallida(&self, perfil: Uuid) {
        for i in 0..self.raices.n_items() {
            if let Some(n) = self.raices.item(i).and_downcast::<NodoArbol>()
                && n.datos().perfil == perfil
                && n.imp().cargado.get()
            {
                n.poner_hijos(vec![mensaje(perfil, "No se pudo conectar", true)]);
                n.imp().cargado.set(false);
            }
        }
    }

    fn marcar(&self, perfil: Uuid, abierta: bool) {
        for i in 0..self.raices.n_items() {
            if let Some(n) = self.raices.item(i).and_downcast::<NodoArbol>() {
                let mut d = n.datos();
                if d.perfil == perfil {
                    let base = d.extra.trim_start_matches("● ").to_string();
                    d.extra = if abierta { format!("● {base}") } else { base };
                    *n.imp().datos.borrow_mut() = Some(d);
                }
            }
        }
        // Repintar las filas visibles.
        self.lista.queue_draw();
        let m = self.arbol.model();
        let _ = m;
    }

    // ───────────── Acciones ─────────────

    fn activar(self: &Rc<Self>, n: &NodoArbol, fila: &gtk::TreeListRow) {
        let Some(app) = self.app.upgrade() else { return };
        let d = n.datos();
        match &d.tipo {
            TipoNodo::Perfil => {
                let a = app.clone();
                app.con_conexion(d.perfil, move |c| {
                    pantallas::editor::abrir(&a, Some(c), "");
                });
            }
            TipoNodo::Objeto(o) if o.objeto.tipo.tiene_filas() => {
                if let Some(c) = app.conexion_de(d.perfil) {
                    pantallas::tabla::abrir(&app, &c, o.objeto.clone(), "datos");
                }
            }
            TipoNodo::Objeto(o) => {
                if let Some(c) = app.conexion_de(d.perfil) {
                    ver_ddl(&app, &c, o.objeto.clone());
                }
            }
            _ => fila.set_expanded(!fila.is_expanded()),
        }
    }

    fn menu(self: &Rc<Self>, ancla: &gtk::TreeExpander, n: &NodoArbol, x: f64, y: f64) {
        let Some(app) = self.app.upgrade() else { return };
        let d = n.datos();
        let mut acc: Vec<(String, &'static str, Rc<dyn Fn()>)> = Vec::new();
        let a = app.clone();
        let perfil = d.perfil;
        let con = move |f: Rc<dyn Fn(&Rc<App>, Rc<ConexionUi>)>| -> Rc<dyn Fn()> {
            let a = a.clone();
            Rc::new(move || {
                let f = f.clone();
                let a2 = a.clone();
                a.con_conexion(perfil, move |c| f(&a2, c));
            })
        };
        match &d.tipo {
            TipoNodo::Perfil => {
                acc.push(("Consulta nueva".into(), "document-new-symbolic", con(Rc::new(|a, c| {
                    pantallas::editor::abrir(a, Some(c), "");
                }))));
                acc.push(("Asistente de consultas".into(), "help-faq-symbolic", con(Rc::new(|a, c| {
                    pantallas::asistente::abrir(a, &c);
                }))));
                acc.push(("Constructor visual".into(), "applications-engineering-symbolic", con(Rc::new(|a, c| pantallas::constructor::abrir(a, &c, None)))));
                acc.push(("Diagrama de relaciones".into(), "network-workgroup-symbolic", con(Rc::new(|a, c| pantallas::diagrama::abrir(a, &c, None, None)))));
                acc.push(("Panel del servidor".into(), "utilities-system-monitor-symbolic", con(Rc::new(|a, c| pantallas::servidor::abrir(a, &c)))));
                if app.perfil(perfil).is_some_and(|p| dbcontroler_motor::sql::usuarios::admite(p.motor.dialecto())) {
                    acc.push(("Usuarios y permisos".into(), "system-users-symbolic", con(Rc::new(|a, c| pantallas::usuarios::abrir(a, &c)))));
                }
                acc.push(("-".into(), "", Rc::new(|| {})));
                acc.push(("Volcar a un archivo SQL…".into(), "document-save-as-symbolic", con(Rc::new(|a, c| pantallas::trabajos::volcar(a, &c, None)))));
                acc.push(("Restaurar desde un archivo SQL…".into(), "document-revert-symbolic", con(Rc::new(|a, c| pantallas::trabajos::restaurar(a, &c)))));
                acc.push(("-".into(), "", Rc::new(|| {})));
                let a2 = app.clone();
                acc.push(("Editar la conexión".into(), "document-edit-symbolic", Rc::new(move || {
                    if let Some(p) = a2.perfil(perfil) {
                        pantallas::conexion::abrir(&a2, Some(p));
                    }
                })));
                if let Some(c) = app.conexion_de(perfil) {
                    let a2 = app.clone();
                    let id = c.id;
                    acc.push(("Desconectar".into(), "network-offline-symbolic", Rc::new(move || a2.cerrar_conexion(id))));
                }
            }
            TipoNodo::Base(b) => {
                // SQL Server: una base de la conexión.
                let b = b.clone();
                let b2 = b.clone();
                acc.push(("Consulta nueva".into(), "document-new-symbolic", con(Rc::new(move |a, c| {
                    pantallas::editor::abrir_en(a, Some(c), Some(b2.clone()), "");
                }))));
                let b2 = b.clone();
                acc.push(("Asistente de consultas".into(), "help-faq-symbolic", con(Rc::new(move |a, c| {
                    pantallas::asistente::abrir_en(a, &c, Some(b2.clone()));
                }))));
                let b2 = b.clone();
                acc.push(("Constructor visual".into(), "applications-engineering-symbolic", con(Rc::new(move |a, c| {
                    pantallas::constructor::abrir_en(a, &c, Some(b2.clone()), None)
                }))));
                let b2 = b.clone();
                acc.push(("Diagrama de relaciones".into(), "network-workgroup-symbolic", con(Rc::new(move |a, c| {
                    pantallas::diagrama::abrir(a, &c, Some(b2.clone()), None)
                }))));
                acc.push(("-".into(), "", Rc::new(|| {})));
                let b2 = b.clone();
                acc.push(("Volcar a un archivo SQL…".into(), "document-save-as-symbolic", con(Rc::new(move |a, c| {
                    pantallas::trabajos::volcar_en(a, &c, None, Some(b2.clone()))
                }))));
                let b2 = b.clone();
                acc.push(("Restaurar desde un archivo SQL…".into(), "document-revert-symbolic", con(Rc::new(move |a, c| {
                    pantallas::trabajos::restaurar_en(a, &c, Some(b2.clone()))
                }))));
                acc.push(("-".into(), "", Rc::new(|| {})));
                let dialecto = app.perfil(perfil).map(|p| p.motor.dialecto()).unwrap_or(dbcontroler_motor::Dialecto::SqlServer);
                let nombre = dialecto.citar_si_hace_falta(&b);
                let anc = ancla.clone();
                acc.push(("Copiar el nombre".into(), "edit-copy-symbolic", Rc::new(move || widgets::copiar(&anc, &nombre))));
            }
            TipoNodo::Esquema { base, esquema } => {
                let motor = app.perfil(perfil).map(|p| p.motor).unwrap_or(Motor::Postgres);
                // Base en la que se trabaja desde este esquema: la del nodo
                // (SQL Server), el propio esquema (MySQL y MariaDB, donde la
                // base es el esquema) o la de la conexión.
                let base_trabajo: Option<String> = match motor {
                    Motor::MySql | Motor::MariaDb => Some(esquema.clone()),
                    Motor::Sqlite => None,
                    Motor::SqlServer | Motor::Postgres => base.clone(),
                };
                let e = esquema.clone();
                let b2 = base_trabajo.clone();
                acc.push(("Consulta nueva".into(), "document-new-symbolic", con(Rc::new(move |a, c| {
                    pantallas::editor::abrir_en(a, Some(c), b2.clone(), "");
                }))));
                let (b2, e2) = (base_trabajo.clone(), e.clone());
                acc.push(("Diagrama de relaciones".into(), "network-workgroup-symbolic", con(Rc::new(move |a, c| {
                    pantallas::diagrama::abrir(a, &c, b2.clone(), Some(e2.clone()))
                }))));
                let (b2, e3) = (base.clone(), e.clone());
                acc.push(("Tabla nueva…".into(), "list-add-symbolic", con(Rc::new(move |a, c| pantallas::disenador::nueva_tabla(a, &c, b2.clone(), Some(e3.clone()))))));
                // Citado si hace falta (`[Ventas 2024]`), con la base delante
                // en SQL Server.
                let dialecto = motor.dialecto();
                let nombre = match (base, motor) {
                    (Some(b), Motor::SqlServer) => format!("{}.{}", dialecto.citar_si_hace_falta(b), dialecto.citar_si_hace_falta(&e)),
                    _ => dialecto.citar_si_hace_falta(&e),
                };
                acc.push(("Copiar el nombre".into(), "edit-copy-symbolic", {
                    let anc = ancla.clone();
                    Rc::new(move || widgets::copiar(&anc, &nombre))
                }));
            }
            TipoNodo::Carpeta { tipo: TipoObjeto::Tabla, ambito, .. } => {
                // En la base y el esquema de la carpeta.
                let (b, e) = match ambito {
                    Ambito::Esquema { base, esquema } => (base.clone(), Some(esquema.clone())),
                    Ambito::Base(b) => (Some(b.clone()), None),
                    Ambito::Servidor => (None, None),
                };
                acc.push(("Tabla nueva…".into(), "list-add-symbolic", con(Rc::new(move |a, c| pantallas::disenador::nueva_tabla(a, &c, b.clone(), e.clone())))));
            }
            TipoNodo::Objeto(o) => {
                let obj = o.objeto.clone();
                let motor = app.perfil(perfil).map(|p| p.motor).unwrap_or(Motor::Postgres);
                let dialecto = motor.dialecto();
                // El nombre con la base (SQL Server): todo lo que se genera
                // desde el árbol actúa sobre este objeto y no sobre otro del
                // mismo nombre de la base de la sesión.
                let nombre_sql = obj.sql(dialecto);
                // Base del objeto: la del editor que se abra y la de la
                // sesión al ejecutar.
                let base_obj = obj.base_de_trabajo(motor);
                if obj.tipo.tiene_filas() {
                    for (titulo, icono, pagina) in [
                        ("Ver los datos", "view-grid-symbolic", "datos"),
                        ("Estructura", "view-list-symbolic", "columnas"),
                        ("DDL", "text-x-script-symbolic", "ddl"),
                    ] {
                        let o2 = obj.clone();
                        acc.push((titulo.into(), icono, con(Rc::new(move |a, c| pantallas::tabla::abrir(a, &c, o2.clone(), pagina)))));
                    }
                    if obj.tipo == TipoObjeto::Tabla {
                        let o2 = obj.clone();
                        acc.push(("Diseñar la tabla".into(), "document-edit-symbolic", con(Rc::new(move |a, c| pantallas::tabla::abrir(a, &c, o2.clone(), "diseno")))));
                    }
                    let sql = format!("SELECT *\nFROM {nombre_sql}");
                    let b2 = base_obj.clone();
                    acc.push(("Consulta SELECT".into(), "document-new-symbolic", con(Rc::new(move |a, c| {
                        pantallas::editor::abrir_en(a, Some(c), b2.clone(), &sql);
                    }))));
                    let sql2 = format!("SELECT *\nFROM {nombre_sql}");
                    let b2 = base_obj.clone();
                    acc.push(("Abrir en el constructor".into(), "applications-engineering-symbolic", con(Rc::new(move |a, c| {
                        pantallas::constructor::abrir_en(a, &c, b2.clone(), Some(sql2.clone()))
                    }))));
                    let o2 = obj.clone();
                    acc.push(("Contar las filas".into(), "accessories-calculator-symbolic", con(Rc::new(move |a, c| contar(a, &c, o2.clone())))));
                    let o2 = obj.clone();
                    acc.push(("Exportar…".into(), "document-save-symbolic", con(Rc::new(move |a, c| {
                        pantallas::exportar::abrir(a, &c, OrigenExportacion::Tabla(o2.clone()), &o2.nombre)
                    }))));
                    if obj.tipo == TipoObjeto::Tabla {
                        let o2 = obj.clone();
                        acc.push(("Importar datos…".into(), "document-open-symbolic", con(Rc::new(move |a, c| pantallas::trabajos::importar(a, &c, o2.clone())))));
                        let o2 = obj.clone();
                        acc.push(("Volcar a SQL…".into(), "document-save-as-symbolic", con(Rc::new(move |a, c| pantallas::trabajos::volcar(a, &c, Some(o2.clone()))))));
                    }
                } else {
                    let o2 = obj.clone();
                    acc.push(("Ver la definición".into(), "text-x-script-symbolic", con(Rc::new(move |a, c| ver_ddl(a, &c, o2.clone())))));
                }
                let anc = ancla.clone();
                let n2 = nombre_sql.clone();
                acc.push(("Copiar el nombre".into(), "edit-copy-symbolic", Rc::new(move || widgets::copiar(&anc, &n2))));
                if obj.tipo == TipoObjeto::Tabla {
                    acc.push(("-".into(), "", Rc::new(|| {})));
                    let vaciar = match dialecto {
                        dbcontroler_motor::Dialecto::Sqlite => format!("DELETE FROM {nombre_sql}"),
                        _ => format!("TRUNCATE TABLE {nombre_sql}"),
                    };
                    let (o2, b2) = (obj.clone(), base_obj.clone());
                    acc.push(("!Vaciar la tabla…".into(), "edit-clear-all-symbolic", con(Rc::new(move |a, c| {
                        let (titulo, confirmar) = nombres_confirmacion(&c, &o2);
                        pantallas::ejecutar_peligrosa(a, &c, &vaciar, &format!("Vaciar «{titulo}»"), &confirmar, b2.clone(), None)
                    }))));
                    let borrar = dbcontroler_motor::sql::ddl::borrar_tabla(dialecto, &obj.ref_tabla(), false).texto();
                    let (o2, b2) = (obj.clone(), base_obj.clone());
                    let yo = Rc::downgrade(self);
                    acc.push(("!Borrar la tabla…".into(), "user-trash-symbolic", con(Rc::new(move |a, c| {
                        let yo = yo.clone();
                        let a2 = a.clone();
                        let c2 = c.clone();
                        let (titulo, confirmar) = nombres_confirmacion(&c, &o2);
                        pantallas::ejecutar_peligrosa(a, &c, &borrar, &format!("Borrar «{titulo}»"), &confirmar, b2.clone(), Some(Rc::new(move || {
                            a2.cargar_catalogo(&c2);
                            if let Some(n) = yo.upgrade() {
                                n.refrescar_perfiles();
                            }
                        })))
                    }))));
                }
            }
            TipoNodo::Columna { .. } => {
                let anc = ancla.clone();
                let t = d.etiqueta.clone();
                acc.push(("Copiar el nombre".into(), "edit-copy-symbolic", Rc::new(move || widgets::copiar(&anc, &t))));
            }
            _ => return,
        }
        widgets::menu_en(ancla, x, y, acc);
    }
}

/// Nombre de una tabla para los diálogos de confirmación: el que se enseña
/// (`base.esquema.tabla` en SQL Server o si es de otra base) y el que hay que
/// escribir en producción (el completo si es de otra base que la de la
/// conexión, para que no quepa duda de a cuál se refiere).
fn nombres_confirmacion(c: &ConexionUi, o: &RefObjeto) -> (String, String) {
    let otra = !c.es_base_de_la_conexion(c.base_de(o).as_deref());
    let completo = match c.motor() {
        Motor::SqlServer => o.ref_tabla().completo(),
        Motor::Postgres if otra => o.ref_tabla().completo(),
        _ => o.ref_tabla().sin_base().completo(),
    };
    let escribir = if otra { completo.clone() } else { o.nombre.clone() };
    (completo, escribir)
}

/// Esquemas visibles: los del filtro del perfil o los que no son del sistema.
fn filtrar_esquemas(c: &ConexionUi, lista: Vec<(String, bool)>) -> Vec<String> {
    let filtro = &c.perfil.filtro_esquemas;
    lista
        .into_iter()
        .filter(|(n, sistema)| if filtro.is_empty() { !sistema } else { filtro.iter().any(|f| f == n) })
        .map(|(n, _)| n)
        .collect()
}

/// Abre la definición de un objeto en un editor nuevo, en la base del
/// objeto (el DDL no la lleva: ejecutarlo en otra crearía o cambiaría otro
/// objeto).
pub fn ver_ddl(app: &Rc<App>, c: &Rc<ConexionUi>, o: RefObjeto) {
    let p = app.servicio.ddl(c.id, o.clone());
    let a = app.clone();
    let c = c.clone();
    glib::spawn_future_local(async move {
        match p.await {
            Ok(t) => {
                let base = c.base_de(&o);
                pantallas::editor::abrir_en(&a, Some(c), base, &t);
            }
            Err(e) => a.mostrar_error_motor(&format!("No se pudo leer la definición de «{}»", o.nombre), &e, Some(&c)),
        }
    });
}

/// Cuenta las filas de una tabla (se puede cancelar desde el aviso).
fn contar(app: &Rc<App>, c: &Rc<ConexionUi>, o: RefObjeto) {
    let (p, _cancelar) = app.servicio.contar_filas(c.id, o.clone());
    app.avisos.mostrar(&format!("Contando las filas de «{}»…", o.nombre), TipoAviso::Info);
    let a = app.clone();
    glib::spawn_future_local(async move {
        match p.await {
            Ok(n) => a.avisos.mostrar(&format!("«{}» tiene {}", o.nombre, formato::plural(n, "fila", "filas")), TipoAviso::Ok),
            Err(e) => a.avisos.mostrar(&format!("No se pudieron contar las filas: {e}"), TipoAviso::Error),
        }
    });
}
