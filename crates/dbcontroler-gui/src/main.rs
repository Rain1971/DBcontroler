//! dbcontroler: gestor visual de bases de datos (GTK 4, sin libadwaita,
//! con estilo de cristal).
//!
//! Opciones (además de las de GTK, que se ignoran):
//!
//! * `--aislado`: llavero en memoria; no se guarda la sesión del editor.
//!   Con `DBCONTROLER_CLAVES="uuid=clave;…"` se siembra ese llavero (solo
//!   para probar contra servidores privados de prueba).
//! * `--captura <archivo.png> <pantalla>`: abre la pantalla, la dibuja en
//!   un PNG y termina (implica `--aislado`). Ver `captura.rs` para la lista
//!   de pantallas; con el sufijo `-claro` se usa el tema claro. La conexión
//!   que se abre es la primera del archivo de conexiones, o la que diga
//!   `DBCONTROLER_CAPTURA_CONEXION` (nombre).
//! * `--version`, `--help`.

mod acciones;
mod app;
mod captura;
mod cuadricula;
mod dibujo;
mod editor;
mod estilo;
mod formato;
mod graficos;
mod iconos;
mod navegador;
mod pantallas;
mod preferencias;
#[cfg(test)]
mod pruebas;
mod validaciones;
mod widgets;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use app::{APP_ID, App, Arranque};

const AYUDA: &str = "Uso: dbcontroler [--aislado] [--captura <archivo.png> <pantalla>] [--version] [--help]

  --aislado     llavero en memoria y sin guardar la sesión del editor
  --captura     dibuja una pantalla en un PNG y termina (implica --aislado)
  --version     muestra la versión
  --help        muestra esta ayuda";

fn leer_argumentos() -> Result<Option<Arranque>, String> {
    let mut a = Arranque::default();
    let mut args = std::env::args().skip(1);
    while let Some(x) = args.next() {
        match x.as_str() {
            "--aislado" => a.aislado = true,
            "--captura" => {
                let ruta = args.next().ok_or("falta el archivo de --captura")?;
                let pantalla = args.next().ok_or("falta la pantalla de --captura")?;
                a.captura = Some((PathBuf::from(ruta), pantalla));
                a.aislado = true;
            }
            "--version" | "-V" => {
                println!("dbcontroler {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--help" | "-h" => {
                println!("dbcontroler {}: gestor visual de bases de datos\n\n{AYUDA}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            _ => {}
        }
    }
    Ok(Some(a))
}

fn main() -> glib::ExitCode {
    let arranque = match leer_argumentos() {
        Ok(Some(a)) => a,
        Ok(None) => return glib::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dbcontroler: {e}");
            return glib::ExitCode::FAILURE;
        }
    };
    dbcontroler_motor::iniciar();
    let mut flags = gtk::gio::ApplicationFlags::empty();
    if arranque.aislado {
        // Una captura o una prueba no debe reutilizar una ventana ya abierta.
        flags |= gtk::gio::ApplicationFlags::NON_UNIQUE;
    }
    let aplicacion = gtk::Application::builder().application_id(APP_ID).flags(flags).build();
    let estado: Rc<RefCell<Option<Rc<App>>>> = Rc::new(RefCell::new(None));
    let codigo = Rc::new(RefCell::new(glib::ExitCode::SUCCESS));
    {
        let estado = estado.clone();
        let codigo = codigo.clone();
        aplicacion.connect_activate(move |aplicacion| {
            if let Some(app) = estado.borrow().as_ref() {
                app.ventana.present();
                return;
            }
            match App::construir(aplicacion, arranque.clone()) {
                Ok(app) => {
                    app.ventana.present();
                    if let Some((ruta, pantalla)) = arranque.captura.clone() {
                        captura::programar(&app, ruta, pantalla, codigo.clone());
                    }
                    *estado.borrow_mut() = Some(app);
                }
                Err(e) => {
                    eprintln!("dbcontroler: {e:#}");
                    *codigo.borrow_mut() = glib::ExitCode::FAILURE;
                    aplicacion.quit();
                }
            }
        });
    }
    // Los argumentos propios no se pasan a GTK.
    let programa = std::env::args().next().unwrap_or_else(|| "dbcontroler".into());
    let r = aplicacion.run_with_args(&[programa]);
    let c = *codigo.borrow();
    if c != glib::ExitCode::SUCCESS { c } else { r }
}
