//! Historial de consultas y scripts guardados: una lista filtrable para el
//! panel inferior del editor y una pestaña completa (Ctrl+H) con el
//! historial de todas las conexiones y los scripts.

use std::any::Any;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use dbcontroler_motor::historial::{EntradaHistorial, FiltroHistorial, Scripts};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;
use uuid::Uuid;

use crate::app::{App, Pestana};
use crate::formato;
use crate::widgets::{self, TipoAviso};

thread_local! {
    static ABIERTOS: RefCell<Vec<Weak<dyn Fn()>>> = const { RefCell::new(Vec::new()) };
}

/// Refresca las listas de historial visibles (llega una entrada nueva).
pub fn refrescar_abiertos(_app: &App) {
    ABIERTOS.with(|a| {
        a.borrow_mut().retain(|w| w.strong_count() > 0);
        let vivos: Vec<Rc<dyn Fn()>> = a.borrow().iter().filter_map(Weak::upgrade).collect();
        for f in vivos {
            f();
        }
    });
}

/// Lista de historial. `conexion` dice de qué perfil (o de todos);
/// `al_elegir` recibe la entrada (SQL, conexión y base) al hacer doble clic.
pub fn lista(app: &Rc<App>, conexion: Rc<dyn Fn() -> Option<Uuid>>, al_elegir: Rc<dyn Fn(EntradaHistorial)>) -> (gtk::Box, Rc<dyn Fn()>) {
    let raiz = widgets::vbox(0);
    let barra = widgets::hbox(8);
    barra.add_css_class("barra-herramientas");
    let buscar = gtk::SearchEntry::new();
    buscar.set_placeholder_text(Some("Buscar en el historial…"));
    buscar.set_hexpand(true);
    let errores = gtk::CheckButton::with_label("Solo con error");
    barra.append(&buscar);
    barra.append(&errores);
    raiz.append(&widgets::barra_desplazable(&barra));
    let lista = gtk::ListBox::new();
    lista.add_css_class("cristal");
    lista.set_selection_mode(gtk::SelectionMode::Single);
    let vacio = widgets::vacio("document-open-recent-symbolic", "Sin consultas todavía", "Las consultas que ejecute aparecerán aquí con su duración y sus filas.", None);
    let pila = gtk::Stack::new();
    pila.add_named(&widgets::desplazable(&lista), Some("lista"));
    pila.add_named(&vacio, Some("vacio"));
    pila.set_vexpand(true);
    raiz.append(&pila);
    let entradas: Rc<RefCell<Vec<EntradaHistorial>>> = Rc::new(RefCell::new(Vec::new()));

    let a = Rc::downgrade(app);
    let (l2, b2, e2, p2, en2) = (lista.clone(), buscar.clone(), errores.clone(), pila.clone(), entradas.clone());
    let refrescar: Rc<dyn Fn()> = Rc::new(move || {
        let Some(app) = a.upgrade() else { return };
        let texto = b2.text().trim().to_string();
        let filtro = FiltroHistorial {
            conexion: conexion(),
            texto: if texto.is_empty() { None } else { Some(texto) },
            solo_errores: e2.is_active(),
            maximo: 300,
            ..FiltroHistorial::default()
        };
        let p = app.servicio.historial(filtro);
        let (l, pila, entradas) = (l2.clone(), p2.clone(), en2.clone());
        glib::spawn_future_local(async move {
            let Ok(lista) = p.await else { return };
            while let Some(h) = l.first_child() {
                l.remove(&h);
            }
            for e in &lista {
                l.append(&fila(e));
            }
            pila.set_visible_child_name(if lista.is_empty() { "vacio" } else { "lista" });
            *entradas.borrow_mut() = lista;
        });
    });
    {
        let r = refrescar.clone();
        buscar.connect_search_changed(move |_| r());
        let r = refrescar.clone();
        errores.connect_toggled(move |_| r());
    }
    lista.connect_row_activated(move |_, f| {
        let e = entradas.borrow().get(f.index() as usize).cloned();
        if let Some(e) = e {
            al_elegir(e);
        }
    });
    ABIERTOS.with(|x| x.borrow_mut().push(Rc::downgrade(&refrescar)));
    refrescar();
    // La lista guarda viva su función de refresco.
    let r2 = refrescar.clone();
    raiz.connect_destroy(move |_| {
        let _ = &r2;
    });
    (raiz, refrescar)
}

fn fila(e: &EntradaHistorial) -> gtk::Box {
    let f = widgets::hbox(10);
    let icono = if e.error.is_some() { "dialog-error-symbolic" } else { "object-select-symbolic" };
    let i = widgets::icono(icono, 14);
    i.add_css_class(if e.error.is_some() { "error-texto" } else { "ok-texto" });
    i.set_valign(gtk::Align::Start);
    f.append(&i);
    let textos = widgets::vbox(2);
    textos.set_hexpand(true);
    let sql = widgets::etiqueta(&formato::recortar(&e.sql, 160), &["monoespacio", "pequeno"]);
    sql.set_ellipsize(gtk::pango::EllipsizeMode::End);
    textos.append(&sql);
    // La conexión y la base en la que se ejecutó.
    let donde = match &e.base {
        Some(b) => format!("{} · {b}", e.nombre_conexion),
        None => e.nombre_conexion.clone(),
    };
    let mut datos = vec![e.fecha.format("%d/%m/%Y %H:%M").to_string(), donde];
    datos.push(format!("{} ms", formato::numero(e.duracion_ms)));
    if let Some(n) = e.filas {
        datos.push(formato::plural(n, "fila", "filas"));
    }
    textos.append(&widgets::etiqueta(&datos.join(" · "), &["tenue", "pequeno"]));
    if let Some(err) = &e.error {
        let l = widgets::etiqueta(&formato::recortar(err, 160), &["error-texto", "pequeno"]);
        l.set_ellipsize(gtk::pango::EllipsizeMode::End);
        textos.append(&l);
    }
    f.append(&textos);
    f.set_tooltip_text(Some(&formato::recortar(&e.sql, 1500)));
    f
}

/// Pestaña del historial y los scripts (Ctrl+H).
pub struct PestanaHistorial {
    raiz: gtk::Box,
    _refrescar: Rc<dyn Fn()>,
}

impl Pestana for PestanaHistorial {
    fn raiz(&self) -> gtk::Widget {
        self.raiz.clone().upcast()
    }
    fn titulo(&self) -> String {
        "Historial y scripts".into()
    }
    fn icono(&self) -> &'static str {
        "document-open-recent-symbolic"
    }
    fn como_any(&self) -> &dyn Any {
        self
    }
}

/// Abre (o muestra) la pestaña del historial.
pub fn abrir(app: &Rc<App>) {
    if let Some(p) = app.pestanas().into_iter().find(|p| p.como_any().is::<PestanaHistorial>()) {
        app.mostrar_pestana(&p.raiz());
        return;
    }
    let a = Rc::downgrade(app);
    let (hist, refrescar) = lista(
        app,
        Rc::new(|| None),
        Rc::new(move |e: EntradaHistorial| {
            let Some(app) = a.upgrade() else { return };
            // En la conexión y la base en las que se ejecutó (no en la de la
            // pestaña activa).
            match app.perfil(e.conexion) {
                Some(p) => {
                    let a2 = app.clone();
                    app.con_conexion(p.id, move |c| {
                        crate::pantallas::editor::abrir_en(&a2, Some(c), e.base.clone(), &e.sql);
                    });
                }
                None => {
                    crate::pantallas::editor::abrir(&app, None, &e.sql);
                }
            }
        }),
    );
    let raiz = widgets::hbox(12);
    raiz.set_margin_top(12);
    raiz.set_margin_start(12);
    raiz.set_margin_end(12);
    raiz.set_margin_bottom(12);
    let izq = widgets::tarjeta(8);
    izq.set_hexpand(true);
    izq.append(&widgets::etiqueta("Consultas ejecutadas", &["titulo-tarjeta"]));
    izq.append(&widgets::etiqueta("Doble clic para abrirla en un editor.", &["dim", "pequeno"]));
    izq.append(&hist);
    raiz.append(&izq);
    let der = widgets::tarjeta(8);
    der.set_size_request(380, -1);
    der.append(&widgets::etiqueta("Scripts guardados", &["titulo-tarjeta"]));
    let scripts = gtk::ListBox::new();
    scripts.add_css_class("cristal");
    der.append(&widgets::desplazable(&scripts));
    raiz.append(&der);
    rellenar_scripts(app, &scripts);
    app.anadir_pestana(Rc::new(PestanaHistorial { raiz, _refrescar: refrescar }));
}

fn rellenar_scripts(app: &Rc<App>, lista: &gtk::ListBox) {
    let s = Scripts::en(&app.servicio.rutas().scripts());
    while let Some(h) = lista.first_child() {
        lista.remove(&h);
    }
    let todos = s.listar(None).unwrap_or_default();
    if todos.is_empty() {
        lista.append(&widgets::vacio("document-save-symbolic", "Sin scripts", "Guarde una consulta con Ctrl+S para tenerla aquí.", None));
        return;
    }
    for sc in todos {
        let f = widgets::hbox(8);
        f.append(&widgets::icono("text-x-script-symbolic", 16));
        let t = widgets::vbox(2);
        t.set_hexpand(true);
        t.append(&widgets::etiqueta(&sc.nombre, &[]));
        let conexion = sc.conexion.and_then(|id| app.perfil(id)).map(|p| p.nombre).unwrap_or_else(|| "sin conexión".into());
        t.append(&widgets::etiqueta(&format!("{} · {} · {}", sc.modificado.format("%d/%m/%Y %H:%M"), conexion, formato::tamano(sc.bytes)), &["tenue", "pequeno"]));
        f.append(&t);
        let abrir = widgets::boton_icono("document-open-symbolic", "Abrir en un editor");
        let papelera = widgets::boton_icono("user-trash-symbolic", "Mover a la papelera");
        f.append(&abrir);
        f.append(&papelera);
        {
            let (a, ruta, perfil, nombre, base) = (Rc::downgrade(app), sc.ruta.clone(), sc.conexion, sc.nombre.clone(), sc.base.clone());
            abrir.connect_clicked(move |_| {
                let Some(app) = a.upgrade() else { return };
                let texto = Scripts::en(&app.servicio.rutas().scripts()).leer(&ruta).unwrap_or_default();
                let nombre = nombre.clone();
                let base = base.clone();
                let abrir_en = move |app: &Rc<App>, c: Option<Rc<crate::app::ConexionUi>>| {
                    let base = if c.is_some() { base.clone() } else { None };
                    let e = crate::pantallas::editor::abrir_en(app, c, base, &texto);
                    app.retitular(&e.raiz(), &nombre);
                };
                match perfil.and_then(|p| app.perfil(p)) {
                    Some(p) => {
                        let a2 = app.clone();
                        app.con_conexion(p.id, move |c| abrir_en(&a2, Some(c)));
                    }
                    None => abrir_en(&app, None),
                }
            });
            let (a, ruta, l) = (Rc::downgrade(app), sc.ruta.clone(), lista.clone());
            papelera.connect_clicked(move |_| {
                let Some(app) = a.upgrade() else { return };
                match Scripts::en(&app.servicio.rutas().scripts()).a_la_papelera(&ruta) {
                    Ok(()) => {
                        app.avisos.mostrar("Script movido a la papelera", TipoAviso::Ok);
                        rellenar_scripts(&app, &l);
                    }
                    Err(e) => app.avisos.mostrar(&format!("No se pudo mover a la papelera: {e}"), TipoAviso::Error),
                }
            });
        }
        lista.append(&f);
    }
}
