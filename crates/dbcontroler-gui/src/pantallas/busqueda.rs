//! Búsqueda global (Ctrl+K): tablas y vistas de las conexiones abiertas,
//! conexiones, scripts guardados e historial, en una sola lista.

use std::cell::RefCell;
use std::rc::Rc;

use dbcontroler_motor::historial::{EntradaHistorial, FiltroHistorial, Scripts};
use dbcontroler_motor::introspeccion::{RefObjeto, TipoObjeto};
use dbcontroler_motor::resultado::normalizar;
use dbcontroler_motor::sql::TipoTablaCat;
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::App;
use crate::formato;
use crate::widgets;

type Accion = Rc<dyn Fn(&Rc<App>)>;

struct Resultado {
    icono: &'static str,
    titulo: String,
    detalle: String,
    accion: Accion,
}

pub fn abrir(app: &Rc<App>) {
    abrir_con(app, "");
}

/// Abre la búsqueda con un texto ya escrito.
pub fn abrir_con(app: &Rc<App>, texto: &str) {
    let ventana = gtk::Window::builder().transient_for(&app.ventana).modal(true).title("Buscar").default_width(680).default_height(520).build();
    ventana.add_css_class("dialogo-cristal");
    ventana.add_css_class("busqueda");
    ventana.add_css_class(app.tema().clase());
    let caja = widgets::vbox(10);
    caja.add_css_class("cuerpo");
    let entrada = gtk::SearchEntry::new();
    entrada.set_placeholder_text(Some("Tablas, vistas, conexiones, scripts, historial…"));
    entrada.set_text(texto);
    caja.append(&entrada);
    let lista = gtk::ListBox::new();
    lista.add_css_class("cristal");
    let s = widgets::desplazable(&lista);
    caja.append(&s);
    caja.append(&widgets::etiqueta("Intro abre el primero · ↑↓ para elegir · Esc cierra", &["tenue", "pequeno"]));
    let barra = gtk::WindowHandle::new();
    let t = widgets::etiqueta("Búsqueda global", &["titulo-dialogo"]);
    t.set_margin_top(14);
    t.set_margin_start(22);
    barra.set_child(Some(&t));
    ventana.set_titlebar(Some(&barra));
    ventana.set_child(Some(&caja));

    let historial: Rc<RefCell<Vec<EntradaHistorial>>> = Rc::new(RefCell::new(Vec::new()));
    let resultados: Rc<RefCell<Vec<Resultado>>> = Rc::new(RefCell::new(Vec::new()));
    let a = Rc::downgrade(app);
    let (l2, r2, h2) = (lista.clone(), resultados.clone(), historial.clone());
    let rellenar = Rc::new(move |texto: &str| {
        let Some(app) = a.upgrade() else { return };
        let r = buscar(&app, texto, &h2.borrow());
        while let Some(h) = l2.first_child() {
            l2.remove(&h);
        }
        for x in &r {
            let f = widgets::hbox(10);
            f.append(&widgets::icono(x.icono, 18));
            let t = widgets::vbox(1);
            t.set_hexpand(true);
            let titulo = widgets::etiqueta(&x.titulo, &[]);
            titulo.set_ellipsize(gtk::pango::EllipsizeMode::End);
            t.append(&titulo);
            let d = widgets::etiqueta(&x.detalle, &["tenue", "pequeno"]);
            d.set_ellipsize(gtk::pango::EllipsizeMode::End);
            t.append(&d);
            f.append(&t);
            l2.append(&f);
        }
        if let Some(f) = l2.row_at_index(0) {
            l2.select_row(Some(&f));
        }
        *r2.borrow_mut() = r;
    });
    // El historial llega en segundo plano.
    {
        let p = app.servicio.historial(FiltroHistorial { maximo: 200, ..FiltroHistorial::default() });
        let (h, rell, e) = (historial.clone(), rellenar.clone(), entrada.clone());
        glib::spawn_future_local(async move {
            if let Ok(lista) = p.await {
                *h.borrow_mut() = lista;
                rell(&e.text());
            }
        });
    }
    rellenar(texto);
    {
        let rell = rellenar.clone();
        entrada.connect_search_changed(move |e| rell(&e.text()));
    }
    let activar = {
        let (a, r, v) = (Rc::downgrade(app), resultados.clone(), ventana.clone());
        Rc::new(move |i: usize| {
            let Some(app) = a.upgrade() else { return };
            let acc = r.borrow().get(i).map(|x| x.accion.clone());
            if let Some(acc) = acc {
                v.close();
                acc(&app);
            }
        })
    };
    {
        let (act, l) = (activar.clone(), lista.clone());
        entrada.connect_activate(move |_| act(l.selected_row().map(|r| r.index() as usize).unwrap_or(0)));
        let act = activar.clone();
        lista.connect_row_activated(move |_, f| act(f.index() as usize));
    }
    let teclas = gtk::EventControllerKey::new();
    teclas.set_propagation_phase(gtk::PropagationPhase::Capture);
    let (l, v) = (lista.clone(), ventana.clone());
    teclas.connect_key_pressed(move |_, k, _, _| {
        use gtk::gdk::Key;
        match k {
            Key::Escape => {
                v.close();
                glib::Propagation::Stop
            }
            Key::Down | Key::Up => {
                let i = l.selected_row().map(|r| r.index()).unwrap_or(0) + if k == Key::Down { 1 } else { -1 };
                if let Some(f) = l.row_at_index(i.max(0)) {
                    l.select_row(Some(&f));
                }
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    ventana.add_controller(teclas);
    ventana.present();
    entrada.grab_focus();
}

fn buscar(app: &Rc<App>, texto: &str, historial: &[EntradaHistorial]) -> Vec<Resultado> {
    let q = normalizar(texto.trim());
    let encaja = |t: &str| q.is_empty() || normalizar(t).contains(&q);
    let mut r = Vec::new();
    for c in app.conexiones.borrow().values() {
        let cat = c.catalogo();
        for t in &cat.tablas {
            if !encaja(&t.tabla.nombre) {
                continue;
            }
            let (icono, tipo) = match t.tipo {
                TipoTablaCat::Tabla | TipoTablaCat::TablaExterna => ("view-grid-symbolic", TipoObjeto::Tabla),
                _ => ("view-reveal-symbolic", TipoObjeto::Vista),
            };
            // De la base del catálogo (que es de una base concreta), no de
            // la que tenga la sesión cuando se abra.
            let obj = c.con_base(RefObjeto { base: None, esquema: t.tabla.esquema.clone(), nombre: t.tabla.nombre.clone(), tipo }, cat.base.as_deref());
            let id = c.id;
            let mut detalle = format!("{} · {}", if tipo == TipoObjeto::Tabla { "Tabla" } else { "Vista" }, c.perfil.nombre);
            if let (Some(b), dbcontroler_motor::Motor::SqlServer | dbcontroler_motor::Motor::Postgres) = (&obj.base, c.motor()) {
                detalle.push_str(&format!(" · {b}"));
            }
            if let Some(e) = &t.tabla.esquema {
                detalle.push_str(&format!(" · {e}"));
            }
            if let Some(f) = t.filas_aprox {
                detalle.push_str(&format!(" · ~{} filas", formato::compacto(f as f64)));
            }
            r.push(Resultado {
                icono,
                titulo: t.tabla.nombre.clone(),
                detalle,
                accion: Rc::new(move |app| {
                    if let Some(c) = app.conexion(id) {
                        crate::pantallas::tabla::abrir(app, &c, obj.clone(), "datos");
                    }
                }),
            });
            if r.len() > 60 {
                break;
            }
        }
    }
    for p in app.perfiles.borrow().iter() {
        if encaja(&p.nombre) {
            let id = p.id;
            r.push(Resultado {
                icono: "network-server-symbolic",
                titulo: p.nombre.clone(),
                detalle: format!("Conexión · {} · {}", p.motor.nombre(), p.destino_legible()),
                accion: Rc::new(move |app| {
                    let a = app.clone();
                    app.con_conexion(id, move |c| {
                        crate::pantallas::editor::abrir(&a, Some(c), "");
                    });
                }),
            });
        }
    }
    for s in Scripts::en(&app.servicio.rutas().scripts()).listar(None).unwrap_or_default() {
        if encaja(&s.nombre) {
            let (ruta, perfil, base) = (s.ruta.clone(), s.conexion, s.base.clone());
            r.push(Resultado {
                icono: "text-x-script-symbolic",
                titulo: s.nombre.clone(),
                detalle: format!("Script · {}", s.modificado.format("%d/%m/%Y %H:%M")),
                accion: Rc::new(move |app| {
                    // En la conexión y la base en las que se guardó.
                    let t = Scripts::en(&app.servicio.rutas().scripts()).leer(&ruta).unwrap_or_default();
                    match perfil.and_then(|p| app.perfil(p)) {
                        Some(p) => {
                            let (a, base) = (app.clone(), base.clone());
                            app.con_conexion(p.id, move |c| {
                                crate::pantallas::editor::abrir_en(&a, Some(c), base, &t);
                            });
                        }
                        None => {
                            crate::pantallas::editor::abrir(app, None, &t);
                        }
                    }
                }),
            });
        }
    }
    if !q.is_empty() {
        for h in historial.iter().filter(|h| encaja(&h.sql)).take(30) {
            let (sql, base) = (h.sql.clone(), h.base.clone());
            let perfil = h.conexion;
            r.push(Resultado {
                icono: "document-open-recent-symbolic",
                titulo: formato::recortar(&h.sql, 90),
                detalle: format!("Historial · {} · {}", h.nombre_conexion, h.fecha.format("%d/%m/%Y %H:%M")),
                accion: Rc::new(move |app| {
                    let (sql, base) = (sql.clone(), base.clone());
                    let a = app.clone();
                    if app.perfil(perfil).is_some() {
                        app.con_conexion(perfil, move |c| {
                            crate::pantallas::editor::abrir_en(&a, Some(c), base, &sql);
                        });
                    } else {
                        crate::pantallas::editor::abrir(app, None, &sql);
                    }
                }),
            });
        }
    }
    r
}
