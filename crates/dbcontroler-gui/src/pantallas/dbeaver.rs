//! Importar conexiones de DBeaver: busca sus `data-sources.json`
//! (instalación normal, Flatpak y Snap), enseña lo encontrado con casillas
//! y avisos, y guarda las elegidas. Las contraseñas solo se importan si se
//! pide expresamente y van directas al llavero.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use dbcontroler_motor::dbeaver::{self, ImportacionDbeaver};
use dbcontroler_motor::perfil::Entorno;
use dbcontroler_motor::secretos::SecretosPerfil;
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::App;
use crate::widgets::{self, TipoAviso};

pub fn abrir(app: &Rc<App>) {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let archivos = dbeaver::buscar(&home);
    let cuerpo = widgets::vbox(12);
    cuerpo.set_size_request(620, -1);
    let origen = widgets::etiqueta("", &["dim", "pequeno", "monoespacio"]);
    origen.set_wrap(true);
    cuerpo.append(&origen);
    let contrasenas = gtk::CheckButton::with_label("Importar también las contraseñas");
    cuerpo.append(&contrasenas);
    cuerpo.append(&widgets::parrafo(
        "DBeaver guarda las contraseñas cifradas con una clave que es la misma en todas las instalaciones, así que cualquiera que lea el archivo puede descifrarlas. Si las importa, irán al llavero del sistema.",
        &["tenue", "pequeno"],
    ));
    let lista = widgets::vbox(8);
    cuerpo.append(&lista);
    let estado: Rc<RefCell<Option<(PathBuf, ImportacionDbeaver)>>> = Rc::new(RefCell::new(None));
    let casillas: Rc<RefCell<Vec<gtk::CheckButton>>> = Rc::new(RefCell::new(Vec::new()));
    let elegir = widgets::boton("Elegir otro data-sources.json…", Some("document-open-symbolic"), "cristal");
    elegir.set_halign(gtk::Align::Start);
    cuerpo.append(&elegir);

    let cargar: Rc<dyn Fn(PathBuf)> = {
        let (a, lista, origen, estado, casillas, contrasenas) = (Rc::downgrade(app), lista.clone(), origen.clone(), estado.clone(), casillas.clone(), contrasenas.clone());
        Rc::new(move |ruta: PathBuf| {
            let Some(app) = a.upgrade() else { return };
            origen.set_text(&ruta.display().to_string());
            widgets::vaciar(&lista);
            lista.append(&widgets::rueda());
            let p = app.servicio.importar_dbeaver(ruta.clone(), contrasenas.is_active());
            let (lista, estado, casillas) = (lista.clone(), estado.clone(), casillas.clone());
            glib::spawn_future_local(async move {
                widgets::vaciar(&lista);
                casillas.borrow_mut().clear();
                match p.await {
                    Ok(imp) => {
                        if imp.conexiones.is_empty() {
                            lista.append(&widgets::caja_mensaje("caja-info", "dialog-information-symbolic", "No hay conexiones de motores compatibles en este archivo."));
                        }
                        for c in &imp.conexiones {
                            let t = widgets::tarjeta(6);
                            let f = widgets::hbox(10);
                            let cb = gtk::CheckButton::new();
                            cb.set_active(true);
                            f.append(&cb);
                            f.append(&crate::iconos::motor(c.perfil.motor, 28));
                            let tx = widgets::vbox(2);
                            tx.set_hexpand(true);
                            tx.append(&widgets::etiqueta(&c.perfil.nombre, &["titulo-tarjeta"]));
                            tx.append(&widgets::etiqueta(&c.perfil.destino_legible(), &["tenue", "pequeno", "monoespacio"]));
                            f.append(&tx);
                            if c.perfil.entorno != Entorno::Ninguno {
                                f.append(&widgets::chip_entorno(c.perfil.entorno));
                            }
                            t.append(&f);
                            for a in &c.avisos {
                                t.append(&widgets::etiqueta(&format!("⚠ {a}"), &["aviso-texto", "pequeno"]));
                            }
                            lista.append(&t);
                            casillas.borrow_mut().push(cb);
                        }
                        for (n, motivo) in &imp.omitidas {
                            lista.append(&widgets::etiqueta(&format!("Se omite «{n}»: {motivo}"), &["tenue", "pequeno"]));
                        }
                        *estado.borrow_mut() = Some((PathBuf::new(), imp));
                    }
                    Err(e) => lista.append(&widgets::caja_mensaje("caja-error", "dialog-error-symbolic", &format!("No se pudo leer: {e}"))),
                }
            });
        })
    };
    match archivos.first() {
        Some(r) => cargar(r.clone()),
        None => {
            origen.set_text("No se ha encontrado ninguna instalación de DBeaver en su carpeta personal.");
        }
    }
    {
        let c = cargar.clone();
        let o = origen.clone();
        contrasenas.connect_toggled(move |_| {
            let t = o.text().to_string();
            if t.starts_with('/') {
                c(PathBuf::from(t));
            }
        });
        let c = cargar.clone();
        let v = app.ventana.clone();
        elegir.connect_clicked(move |_| {
            let d = gtk::FileDialog::new();
            d.set_title("Elegir data-sources.json");
            let c = c.clone();
            d.open(Some(&v), gtk::gio::Cancellable::NONE, move |r| {
                if let Ok(f) = r
                    && let Some(p) = f.path()
                {
                    c(p);
                }
            });
        });
    }
    let a = app.clone();
    widgets::dialogo(app.ventana.upcast_ref(), "Importar de DBeaver", &cuerpo, &[("Cancelar", "cristal"), ("Importar las elegidas", "principal")], move |r, _| {
        if r != Some(1) {
            return true;
        }
        let Some((_, imp)) = estado.borrow().as_ref().map(|(p, i)| (p.clone(), i.clone())) else { return true };
        let elegidas: Vec<bool> = casillas.borrow().iter().map(|c| c.is_active()).collect();
        let mut n = 0;
        for (c, si) in imp.conexiones.into_iter().zip(elegidas) {
            if !si {
                continue;
            }
            let mut p = c.perfil;
            // Las de producción se abren sin confirmación automática.
            if p.entorno == Entorno::Produccion {
                p.autocommit = false;
            }
            let s = if contrasenas.is_active() { c.secretos } else { SecretosPerfil::default() };
            let pend = a.servicio.guardar_perfil(p, s);
            let a2 = a.clone();
            glib::spawn_future_local(async move {
                match pend.await {
                    Ok(l) => a2.poner_perfiles(l),
                    Err(e) => a2.avisos.mostrar(&format!("No se pudo importar: {e}"), TipoAviso::Error),
                }
            });
            n += 1;
        }
        a.avisos.mostrar(&format!("{} importadas de DBeaver", crate::formato::plural(n, "conexión", "conexiones")), TipoAviso::Ok);
        true
    });
}
