//! Pantalla de inicio: conexiones como tarjetas con el icono del motor y el
//! color del entorno, conexiones recientes, accesos a «Conexión nueva»,
//! «Abrir archivo SQLite» e «Importar de DBeaver», y consejos.

use std::rc::{Rc, Weak};

use chrono::Timelike;
use dbcontroler_motor::Motor;
use dbcontroler_motor::perfil::{Entorno, PerfilConexion};
use dbcontroler_motor::secretos::SecretosPerfil;
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::App;
use crate::formato;
use crate::widgets::{self, TipoAviso};

pub struct Inicio {
    pub raiz: gtk::ScrolledWindow,
    contenido: gtk::Box,
    app: Weak<App>,
}

impl Inicio {
    pub fn new(app: &Rc<App>) -> Rc<Inicio> {
        let contenido = widgets::vbox(22);
        contenido.add_css_class("contenido");
        contenido.set_margin_top(18);
        contenido.set_margin_start(24);
        contenido.set_margin_end(24);
        contenido.set_margin_bottom(24);
        let raiz = gtk::ScrolledWindow::new();
        raiz.set_hscrollbar_policy(gtk::PolicyType::Never);
        raiz.set_child(Some(&contenido));
        raiz.set_vexpand(true);
        raiz.set_hexpand(true);
        Rc::new(Inicio { raiz, contenido, app: Rc::downgrade(app) })
    }

    /// Vuelve a dibujar las tarjetas.
    pub fn refrescar(&self) {
        let Some(app) = self.app.upgrade() else { return };
        widgets::vaciar(&self.contenido);
        let perfiles = app.perfiles.borrow().clone();
        let abiertas = app.conexiones.borrow().len();

        // Cabecera.
        let hora = chrono::Local::now().hour();
        let saludo = match hora {
            6..=13 => "Buenos días",
            14..=20 => "Buenas tardes",
            _ => "Buenas noches",
        };
        let cab = widgets::hbox(16);
        let textos = widgets::vbox(4);
        textos.set_hexpand(true);
        textos.append(&widgets::etiqueta(saludo, &["saludo"]));
        let sub = match (perfiles.len(), abiertas) {
            (0, _) => "Empiece creando una conexión o abriendo un archivo SQLite.".to_string(),
            (n, 0) => format!("Tiene {}. Pulse una tarjeta para conectarse.", formato::plural(n as u64, "conexión", "conexiones")),
            (n, a) => format!("Tiene {}; {} ahora mismo.", formato::plural(n as u64, "conexión", "conexiones"), formato::plural(a as u64, "abierta", "abiertas")),
        };
        let sub = widgets::etiqueta(&sub, &["subtitulo"]);
        sub.set_wrap(true);
        textos.append(&sub);
        cab.append(&textos);
        // Los botones pasan a otra línea si la ventana es estrecha.
        let acciones = gtk::FlowBox::new();
        acciones.set_selection_mode(gtk::SelectionMode::None);
        acciones.set_valign(gtk::Align::Center);
        acciones.set_halign(gtk::Align::End);
        acciones.set_column_spacing(8);
        acciones.set_row_spacing(8);
        acciones.set_max_children_per_line(4);
        acciones.set_homogeneous(true);
        let nueva = widgets::boton("Conexión nueva", Some("list-add-symbolic"), "principal");
        nueva.set_action_name(Some("win.nueva-conexion"));
        let sqlite = widgets::boton("Abrir archivo SQLite", Some("document-open-symbolic"), "cristal");
        let dbeaver = widgets::boton("Importar de DBeaver", Some("document-revert-symbolic"), "cristal");
        acciones.insert(&nueva, -1);
        acciones.insert(&sqlite, -1);
        acciones.insert(&dbeaver, -1);
        if app.cuaderno.n_pages() > 0 {
            let volver = widgets::boton("Volver a las pestañas", Some("go-next-symbolic"), "cristal");
            let a = self.app.clone();
            volver.connect_clicked(move |_| {
                if let Some(a) = a.upgrade() {
                    a.mostrar_trabajo();
                }
            });
            acciones.insert(&volver, -1);
        }
        cab.append(&acciones);
        self.contenido.append(&cab);
        {
            let a = self.app.clone();
            sqlite.connect_clicked(move |_| {
                if let Some(a) = a.upgrade() {
                    abrir_sqlite(&a);
                }
            });
            let a = self.app.clone();
            dbeaver.connect_clicked(move |_| {
                if let Some(a) = a.upgrade() {
                    crate::pantallas::dbeaver::abrir(&a);
                }
            });
        }

        if perfiles.is_empty() {
            let b = widgets::boton("Crear la primera conexión", Some("list-add-symbolic"), "principal");
            b.add_css_class("enorme");
            b.set_action_name(Some("win.nueva-conexion"));
            let v = widgets::vacio(
                "network-server-symbolic",
                "Todavía no hay conexiones",
                "DBcontroler trabaja con MySQL, MariaDB, PostgreSQL, SQLite y SQL Server. Las contraseñas se guardan en el llavero del sistema, nunca en archivos.",
                Some(&b),
            );
            self.contenido.append(&v);
        } else {
            // Recientes.
            let recientes: Vec<PerfilConexion> = app
                .prefs
                .borrow()
                .recientes
                .iter()
                .filter_map(|id| perfiles.iter().find(|p| p.id.to_string() == *id).cloned())
                .take(4)
                .collect();
            if !recientes.is_empty() {
                self.contenido.append(&widgets::etiqueta("RECIENTES", &["etiqueta-seccion"]));
                self.contenido.append(&self.rejilla(&app, &recientes));
            }
            // El resto, por carpeta. Cada conexión sale una sola vez: las que
            // ya están en «Recientes» no se repiten debajo.
            let restantes: Vec<PerfilConexion> =
                perfiles.iter().filter(|p| !recientes.iter().any(|r| r.id == p.id)).cloned().collect();
            for (titulo, lista) in secciones(&restantes, !recientes.is_empty()) {
                self.contenido.append(&widgets::etiqueta(&titulo, &["etiqueta-seccion"]));
                self.contenido.append(&self.rejilla(&app, &lista));
            }
        }

        // Consejos.
        let consejos = widgets::tarjeta(10);
        consejos.add_css_class("destacada");
        let fila = widgets::hbox(12);
        fila.append(&widgets::insignia("starred-symbolic", false));
        let t = widgets::vbox(6);
        t.append(&widgets::etiqueta("Consejos", &["titulo-tarjeta"]));
        for c in [
            "Ctrl+K busca tablas, scripts y consultas del historial en todas las conexiones abiertas.",
            "Arrastre una tabla del navegador al editor para escribir su nombre, o al constructor visual para añadirla.",
            "¿No sabe SQL? El asistente «¿Qué quieres consultar?» (Ctrl+Mayús+A) entiende frases como «cuántos pedidos por país».",
            "Ctrl+E explica cualquier consulta paso a paso; los errores del servidor se traducen con una sugerencia.",
        ] {
            t.append(&widgets::parrafo(&format!("• {c}"), &["dim"]));
        }
        fila.append(&t);
        consejos.append(&fila);
        self.contenido.append(&consejos);
    }

    fn rejilla(&self, app: &Rc<App>, perfiles: &[PerfilConexion]) -> gtk::FlowBox {
        let f = gtk::FlowBox::new();
        f.set_selection_mode(gtk::SelectionMode::None);
        f.set_homogeneous(true);
        f.set_min_children_per_line(1);
        f.set_max_children_per_line(4);
        f.set_column_spacing(14);
        f.set_row_spacing(14);
        // Toda la tarjeta abre la conexión, también con el teclado (Tab
        // hasta ella e Intro o Espacio): cada tarjeta es un hijo activable.
        f.set_activate_on_single_click(true);
        let ids: Vec<uuid::Uuid> = perfiles.iter().map(|p| p.id).collect();
        for p in perfiles {
            f.insert(&tarjeta(app, p), -1);
        }
        let a = Rc::downgrade(app);
        f.connect_child_activated(move |_, hijo| {
            let (Some(app), Some(id)) = (a.upgrade(), ids.get(hijo.index().max(0) as usize).copied()) else { return };
            let a2 = app.clone();
            app.con_conexion(id, move |c| {
                crate::pantallas::editor::abrir(&a2, Some(c), "");
            });
        });
        f
    }
}

fn tarjeta(app: &Rc<App>, p: &PerfilConexion) -> gtk::Box {
    let t = widgets::tarjeta(0);
    t.add_css_class("conexion");
    t.add_css_class("interactiva");
    t.set_overflow(gtk::Overflow::Hidden);
    t.append(&widgets::franja(p.color_efectivo(), 4));
    let c = widgets::vbox(10);
    c.add_css_class("contenido-tarjeta");
    let fila = widgets::hbox(12);
    fila.append(&crate::iconos::motor(p.motor, 42));
    let textos = widgets::vbox(2);
    textos.set_hexpand(true);
    textos.set_valign(gtk::Align::Center);
    let nombre = widgets::etiqueta(&p.nombre, &["titulo-tarjeta"]);
    nombre.set_ellipsize(gtk::pango::EllipsizeMode::End);
    nombre.set_max_width_chars(26);
    textos.append(&nombre);
    let destino = widgets::etiqueta(&p.destino_legible(), &["destino"]);
    destino.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    destino.set_max_width_chars(34);
    destino.set_width_chars(20);
    destino.set_tooltip_text(Some(&p.destino_legible()));
    textos.append(&destino);
    fila.append(&textos);
    let a = Rc::downgrade(app);
    let perfil = p.clone();
    let accion = move |f: fn(&Rc<App>, &PerfilConexion)| -> Rc<dyn Fn()> {
        let (a, perfil) = (a.clone(), perfil.clone());
        Rc::new(move || {
            if let Some(a) = a.upgrade() {
                f(&a, &perfil);
            }
        })
    };
    let menu = widgets::boton_menu(
        "view-more-symbolic",
        None,
        "Más acciones",
        vec![
            ("Editar".into(), "document-edit-symbolic", accion(|a, p| crate::pantallas::conexion::abrir(a, Some(p.clone())))),
            ("Duplicar".into(), "edit-copy-symbolic", accion(duplicar)),
            ("Panel del servidor".into(), "utilities-system-monitor-symbolic", accion(|a, p| {
                let a2 = a.clone();
                a.con_conexion(p.id, move |c| crate::pantallas::servidor::abrir(&a2, &c));
            })),
            ("-".into(), "", Rc::new(|| {})),
            ("!Borrar la conexión…".into(), "user-trash-symbolic", accion(borrar)),
        ],
    );
    menu.set_valign(gtk::Align::Start);
    fila.append(&menu);
    c.append(&fila);
    let chips = widgets::hbox(6);
    if p.entorno != Entorno::Ninguno {
        chips.append(&widgets::chip_entorno(p.entorno));
    }
    chips.append(&widgets::chip(p.motor.nombre(), "gris"));
    if p.solo_lectura {
        chips.append(&widgets::chip("solo lectura", "azul"));
    }
    if p.ssh.is_some() {
        chips.append(&widgets::chip("SSH", "gris"));
    }
    if app.conexion_de(p.id).is_some() {
        chips.append(&widgets::chip("● conectada", "verde"));
    }
    c.append(&chips);
    t.append(&c);
    t.set_tooltip_text(Some(&format!("Abrir «{}»", p.nombre)));
    t
}

fn duplicar(app: &Rc<App>, p: &PerfilConexion) {
    let mut n = p.clone();
    n.id = uuid::Uuid::new_v4();
    n.nombre = format!("{} (copia)", p.nombre);
    guardar(app, n, SecretosPerfil::default(), "Conexión duplicada (la contraseña no se copia)");
}

fn borrar(app: &Rc<App>, p: &PerfilConexion) {
    let (a, id, nombre) = (app.clone(), p.id, p.nombre.clone());
    widgets::confirmar(
        app.ventana.upcast_ref(),
        "Borrar la conexión",
        &format!("Se borrará «{nombre}» y sus contraseñas del llavero. Los datos de la base no se tocan."),
        "Borrar",
        true,
        move || {
            if let Some(c) = a.conexion_de(id) {
                a.cerrar_conexion(c.id);
            }
            let pend = a.servicio.borrar_perfil(id);
            let a2 = a.clone();
            glib::spawn_future_local(async move {
                match pend.await {
                    Ok(l) => {
                        a2.poner_perfiles(l);
                        a2.avisos.mostrar("Conexión borrada", TipoAviso::Ok);
                    }
                    Err(e) => a2.avisos.mostrar(&format!("No se pudo borrar: {e}"), TipoAviso::Error),
                }
            });
        },
    );
}

/// Guarda un perfil y refresca la lista.
pub fn guardar(app: &Rc<App>, p: PerfilConexion, s: SecretosPerfil, aviso: &str) {
    let pend = app.servicio.guardar_perfil(p, s);
    let (a, aviso) = (app.clone(), aviso.to_string());
    glib::spawn_future_local(async move {
        match pend.await {
            Ok(l) => {
                a.poner_perfiles(l);
                a.avisos.mostrar(&aviso, TipoAviso::Ok);
            }
            Err(e) => a.avisos.mostrar(&format!("No se pudo guardar la conexión: {e}"), TipoAviso::Error),
        }
    });
}

/// Abre un archivo SQLite: crea su perfil (si no existe) y se conecta.
pub fn abrir_sqlite(app: &Rc<App>) {
    let d = gtk::FileDialog::new();
    d.set_title("Abrir una base de datos SQLite");
    let filtro = gtk::FileFilter::new();
    filtro.set_name(Some("Bases SQLite"));
    for p in ["*.sqlite", "*.sqlite3", "*.db", "*.db3"] {
        filtro.add_pattern(p);
    }
    let filtros = gtk::gio::ListStore::new::<gtk::FileFilter>();
    filtros.append(&filtro);
    let todos = gtk::FileFilter::new();
    todos.set_name(Some("Todos los archivos"));
    todos.add_pattern("*");
    filtros.append(&todos);
    d.set_filters(Some(&filtros));
    let a = app.clone();
    d.open(Some(&app.ventana), gtk::gio::Cancellable::NONE, move |r| {
        let Ok(f) = r else { return };
        let Some(ruta) = f.path() else { return };
        if let Some(p) = a.perfiles.borrow().iter().find(|p| p.archivo.as_deref() == Some(ruta.as_path())).cloned() {
            let a2 = a.clone();
            a.con_conexion(p.id, move |c| {
                crate::pantallas::editor::abrir(&a2, Some(c), "");
            });
            return;
        }
        let nombre = ruta.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "SQLite".into());
        let mut p = PerfilConexion::nuevo(&nombre, Motor::Sqlite);
        p.archivo = Some(ruta);
        let id = p.id;
        let pend = a.servicio.guardar_perfil(p, SecretosPerfil::default());
        let a2 = a.clone();
        glib::spawn_future_local(async move {
            match pend.await {
                Ok(l) => {
                    a2.poner_perfiles(l);
                    let a3 = a2.clone();
                    a2.con_conexion(id, move |c| {
                        crate::pantallas::editor::abrir(&a3, Some(c), "");
                    });
                }
                Err(e) => a2.avisos.mostrar(&format!("No se pudo abrir: {e}"), TipoAviso::Error),
            }
        });
    });
}

/// Agrupa las conexiones por carpeta, ordenadas por nombre, sin secciones
/// vacías. Las que no tienen carpeta van bajo «Todas las conexiones», o bajo
/// «Otras conexiones» si encima ya se muestran las recientes.
fn secciones(perfiles: &[PerfilConexion], hay_recientes: bool) -> Vec<(String, Vec<PerfilConexion>)> {
    let mut carpetas: Vec<String> = perfiles.iter().map(|p| p.carpeta.clone()).collect();
    carpetas.sort();
    carpetas.dedup();
    carpetas
        .into_iter()
        .map(|carpeta| {
            let titulo = if !carpeta.is_empty() {
                carpeta.to_uppercase()
            } else if hay_recientes {
                "OTRAS CONEXIONES".to_string()
            } else {
                "TODAS LAS CONEXIONES".to_string()
            };
            let mut lista: Vec<PerfilConexion> = perfiles.iter().filter(|p| p.carpeta == carpeta).cloned().collect();
            lista.sort_by(|a, b| a.nombre.to_lowercase().cmp(&b.nombre.to_lowercase()));
            (titulo, lista)
        })
        .filter(|(_, l)| !l.is_empty())
        .collect()
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn perfil(nombre: &str, carpeta: &str) -> PerfilConexion {
        let mut p = PerfilConexion::nuevo(nombre, Motor::Sqlite);
        p.carpeta = carpeta.into();
        p
    }

    #[test]
    fn sin_recientes_todas_en_una_seccion() {
        let s = secciones(&[perfil("b", ""), perfil("A", "")], false);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].0, "TODAS LAS CONEXIONES");
        assert_eq!(s[0].1.iter().map(|p| p.nombre.as_str()).collect::<Vec<_>>(), ["A", "b"]);
    }

    #[test]
    fn con_recientes_el_resto_es_otras_y_por_carpeta() {
        let s = secciones(&[perfil("x", ""), perfil("y", "trabajo")], true);
        let t: Vec<&str> = s.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(t, ["OTRAS CONEXIONES", "TRABAJO"]);
    }

    #[test]
    fn nada_restante_no_crea_secciones() {
        assert!(secciones(&[], true).is_empty());
    }
}
