//! Capturas de pantalla sin ventana visible: se dibuja la ventana en un
//! `GtkSnapshot` y el renderizador de GSK lo convierte en una textura que se
//! guarda como PNG. Sirve para la documentación y para revisar la interfaz
//! con el backend broadway de GTK, sin tocar el escritorio de nadie.
//!
//! Pantallas: `inicio`, `conexion`, `editor`, `autocompletado`,
//! `resultados`, `ayuda`, `tabla`, `estructura`, `disenador`, `diagrama`,
//! `constructor`, `subconsultas`, `subconsultas-dentro`, `agrupar`, `unir-columnas`, `asistente`, `plan`, `graficos`, `servidor`, `usuarios`,
//! `ajustes`, `busqueda` e `historial`. Con el sufijo `-claro`, en tema claro.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result};
use dbcontroler_motor::introspeccion::{RefObjeto, TipoObjeto};
use gtk4 as gtk;
use gtk4::prelude::*;
use gtk4::{gdk, glib, graphene, gsk};

use crate::app::{App, ConexionUi};
use crate::pantallas;
use crate::preferencias::Tema;

/// Consulta de ejemplo sobre la base de la tienda de demostración.
pub const SQL_TIENDA: &str = "-- Ventas por país del cliente\n\
SELECT c.pais, COUNT(*) AS pedidos, SUM(p.total) AS importe\n\
FROM pedidos p\n\
JOIN clientes c ON c.id = p.cliente_id\n\
WHERE p.fecha >= '2025-01-01'\n\
GROUP BY c.pais\n\
ORDER BY importe DESC;\n";

/// Consulta con una subconsulta en FROM (constructor).
const SQL_SUBCONSULTA: &str = "SELECT c.nombre, c.pais, v.pedidos, v.importe\nFROM clientes c\nJOIN (\n    SELECT p.cliente_id, COUNT(*) AS pedidos, SUM(p.total) AS importe\n    FROM pedidos p\n    WHERE p.fecha >= '2025-01-01'\n    GROUP BY p.cliente_id\n  ) v ON v.cliente_id = c.id\nWHERE c.pais = 'ES'\nORDER BY v.importe DESC\nLIMIT 20";

/// Espera a que la pantalla cargue sus datos y la captura.
pub fn programar(app: &Rc<App>, ruta: PathBuf, pantalla: String, codigo: Rc<RefCell<glib::ExitCode>>) {
    let espera: u64 = std::env::var("DBCONTROLER_CAPTURA_ESPERA_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(4500);
    // Tamaño fijo para que las capturas no dependan de la pantalla (la de
    // broadway sin navegador mide 1024×768): DBCONTROLER_CAPTURA_TAMANO=1440x880.
    let (ancho, alto) = std::env::var("DBCONTROLER_CAPTURA_TAMANO")
        .ok()
        .and_then(|t| t.split_once('x').and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?))))
        .unwrap_or((1440, 880));
    app.ventana.set_size_request(ancho, alto);
    let (pantalla, claro) = match pantalla.strip_suffix("-claro") {
        Some(p) => (p.to_string(), true),
        None => (pantalla, false),
    };
    if claro {
        app.prefs.borrow_mut().tema = Tema::Claro;
        app.aplicar_tema();
    } else {
        app.prefs.borrow_mut().tema = Tema::Oscuro;
        app.aplicar_tema();
    }
    let app2 = app.clone();
    glib::timeout_add_local_once(Duration::from_millis(600), move || {
        ir_a(&app2, &pantalla);
    });
    let app3 = app.clone();
    glib::timeout_add_local_once(Duration::from_millis(600 + espera), move || {
        // Los avisos pasajeros («Conectado con…») taparían las pestañas.
        if std::env::var_os("DBCONTROLER_CAPTURA_AVISOS").is_none() {
            app3.avisos.widget.set_transition_duration(0);
            app3.avisos.widget.set_reveal_child(false);
        }
        let dialogo = dialogo_abierto();
        let app4 = app3.clone();
        let d2 = dialogo.clone();
        tras_cuadro(app3.ventana.upcast_ref(), move || {
            let capturar = move || {
                match guardar_png(&app4.ventana, d2.as_ref(), &ruta) {
                    Ok(()) => println!("captura guardada en {}", ruta.display()),
                    Err(e) => {
                        eprintln!("dbcontroler: no se pudo capturar: {e:#}");
                        *codigo.borrow_mut() = glib::ExitCode::FAILURE;
                    }
                }
                let app5 = app4.clone();
                glib::idle_add_local_once(move || {
                    if let Some(a) = app5.ventana.application() {
                        a.quit();
                    }
                });
            };
            match &dialogo {
                Some(d) => tras_cuadro(d, capturar),
                None => capturar(),
            }
        });
    });
}

/// Llama a `f` una vez, justo después del próximo cuadro de la ventana.
fn tras_cuadro(v: &gtk::Window, f: impl FnOnce() + 'static) {
    let Some(reloj) = v.frame_clock() else {
        f();
        return;
    };
    let f = RefCell::new(Some(f));
    let id: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::new(RefCell::new(None));
    let id2 = id.clone();
    let reloj2 = reloj.clone();
    let h = reloj.connect_after_paint(move |_| {
        if let Some(f) = f.borrow_mut().take() {
            if let Some(h) = id2.borrow_mut().take() {
                reloj2.disconnect(h);
            }
            f();
        }
    });
    *id.borrow_mut() = Some(h);
    v.queue_draw();
    reloj.request_phase(gdk::FrameClockPhase::PAINT);
}

/// Diálogo de cristal visible, si lo hay.
fn dialogo_abierto() -> Option<gtk::Window> {
    let lista = gtk::Window::toplevels();
    (0..lista.n_items())
        .filter_map(|i| lista.item(i).and_downcast::<gtk::Window>())
        .find(|v| v.is_visible() && v.has_css_class("dialogo-cristal"))
}

/// Llama a `f` con la conexión de demostración abierta.
fn con_demo(app: &Rc<App>, f: impl FnOnce(Rc<ConexionUi>) + 'static) {
    let app2 = app.clone();
    let f = RefCell::new(Some(f));
    // Los perfiles se leen en segundo plano al arrancar: se espera a tenerlos.
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let perfiles = app2.perfiles.borrow().clone();
        if perfiles.is_empty() {
            return glib::ControlFlow::Continue;
        }
        let elegido = std::env::var("DBCONTROLER_CAPTURA_CONEXION")
            .ok()
            .and_then(|n| perfiles.iter().find(|p| p.nombre == n).cloned())
            .unwrap_or_else(|| perfiles[0].clone());
        if let Some(f) = f.borrow_mut().take() {
            app2.con_conexion(elegido.id, f);
        }
        glib::ControlFlow::Break
    });
}

/// Tabla de ejemplo (la que más claves foráneas tiene).
fn tabla_ejemplo(c: &ConexionUi) -> Option<RefObjeto> {
    let cat = c.catalogo();
    let t = cat
        .tablas
        .iter()
        .find(|t| t.tabla.nombre == "pedidos")
        .or_else(|| cat.tablas.iter().max_by_key(|t| t.foraneas.len()))?;
    Some(RefObjeto { base: None, esquema: t.tabla.esquema.clone(), nombre: t.tabla.nombre.clone(), tipo: TipoObjeto::Tabla })
}

/// Hace `f` cuando el catálogo de la conexión ya ha llegado.
fn con_catalogo(c: Rc<ConexionUi>, f: impl FnOnce(Rc<ConexionUi>) + 'static) {
    let f = RefCell::new(Some(f));
    let mut intentos = 0;
    glib::timeout_add_local(Duration::from_millis(100), move || {
        intentos += 1;
        if c.catalogo().tablas.is_empty() && intentos < 40 {
            return glib::ControlFlow::Continue;
        }
        if let Some(f) = f.borrow_mut().take() {
            f(c.clone());
        }
        glib::ControlFlow::Break
    });
}

fn despues(ms: u64, f: impl FnOnce() + 'static) {
    glib::timeout_add_local_once(Duration::from_millis(ms), f);
}

fn ir_a(app: &Rc<App>, pantalla: &str) {
    if let Some(a) = app.ganchos.acciones.borrow().get(pantalla).cloned() {
        a();
        return;
    }
    let a = app.clone();
    match pantalla {
        "inicio" => app.mostrar_inicio(),
        "conexion" => pantallas::conexion::abrir_con_motor(app, dbcontroler_motor::Motor::Postgres),
        "ajustes" => pantallas::ajustes::abrir(app),
        "editor" | "autocompletado" | "resultados" | "ayuda" | "plan" | "graficos" => {
            let p = pantalla.to_string();
            con_demo(app, move |c| {
                con_catalogo(c, move |c| {
                    let texto = if p == "autocompletado" {
                        "SELECT p.id, p.fecha, c.nombre\nFROM pedidos p\nJOIN clientes c ON c.id = p.cliente_id\nWHERE c."
                    } else {
                        SQL_TIENDA
                    };
                    let e = pantallas::editor::abrir(&a, Some(c), texto);
                    match p.as_str() {
                        "autocompletado" => despues(800, move || e.autocompletar_al_final()),
                        "resultados" => e.ejecutar_todo(),
                        "ayuda" => {
                            e.ejecutar_todo();
                            despues(600, move || e.explicar());
                        }
                        "plan" => e.plan(false),
                        "graficos" => {
                            e.ejecutar_todo();
                            despues(1200, move || e.mostrar_grafico());
                        }
                        _ => {}
                    }
                });
            });
        }
        "tabla" | "estructura" | "disenador" => {
            let p = pantalla.to_string();
            con_demo(app, move |c| {
                con_catalogo(c, move |c| {
                    if let Some(t) = tabla_ejemplo(&c) {
                        let pagina = match p.as_str() {
                            "tabla" => "datos",
                            "estructura" => "columnas",
                            _ => "diseno",
                        };
                        pantallas::tabla::abrir(&a, &c, t, pagina);
                    }
                });
            });
        }
        "diagrama" => con_demo(app, move |c| con_catalogo(c, move |c| pantallas::diagrama::abrir(&a, &c, None, None))),
        "constructor" => con_demo(app, move |c| {
            con_catalogo(c, move |c| {
                pantallas::constructor::abrir(
                    &a,
                    &c,
                    Some("SELECT c.nombre, c.pais, COUNT(p.id) AS pedidos, SUM(p.total) AS importe\nFROM clientes c\nLEFT JOIN pedidos p ON p.cliente_id = c.id\nWHERE c.pais IN ('ES', 'PT')\nGROUP BY c.nombre, c.pais\nORDER BY importe DESC\nLIMIT 20".into()),
                )
            })
        }),
        "subconsultas" => con_demo(app, move |c| {
            con_catalogo(c, move |c| {
                pantallas::constructor::abrir(
                    &a,
                    &c,
                    Some(SQL_SUBCONSULTA.into()),
                )
            })
        }),
        "subconsultas-dentro" => con_demo(app, move |c| {
            con_catalogo(c, move |c| {
                pantallas::constructor::abrir_y(&a, &c, SQL_SUBCONSULTA.into(), |p| {
                    if let Some(id) = p.ids_cajas().get(1) {
                        p.entrar(*id);
                    }
                })
            })
        }),
        "unir-columnas" => con_demo(app, move |c| {
            con_catalogo(c, move |c| {
                let sql = "SELECT c.nombre, pr.nombre AS producto\nFROM clientes c, productos pr";
                pantallas::constructor::abrir_y(&a, &c, sql.into(), |p| {
                    let p = p.clone();
                    // Tras dibujar las tarjetas: clientes.ciudad sobre productos.nombre.
                    glib::timeout_add_local_once(Duration::from_millis(800), move || {
                        let ids = p.ids_cajas();
                        if ids.len() == 2 && p.soltar_columna((ids[0], "ciudad"), (ids[1], "nombre")) {
                            let p2 = p.clone();
                            glib::timeout_add_local_once(Duration::from_millis(500), move || p2.menu_primera_union());
                        } else {
                            eprintln!("no se pudo soltar la columna");
                        }
                    });
                })
            })
        }),
        "agrupar" => con_demo(app, move |c| {
            con_catalogo(c, move |c| {
                let sql = "SELECT c.nombre, p.fecha, l.cantidad, l.precio\nFROM clientes c\nJOIN pedidos p ON p.cliente_id = c.id\nJOIN lineas_pedido l ON l.pedido_id = p.id\nWHERE p.estado = 'pagado'";
                pantallas::constructor::abrir_y(&a, &c, sql.into(), |p| {
                    let ids = p.ids_cajas();
                    for id in ids.iter().skip(1) {
                        p.elegir(*id);
                    }
                    p.agrupar_seleccion();
                })
            })
        }),
        "asistente" => con_demo(app, move |c| {
            con_catalogo(c, move |c| {
                let asis = pantallas::asistente::abrir(&a, &c);
                asis.interpretar_frase("cuántos pedidos por país del cliente con total mayor que 100 de mayor a menor, los 10 primeros");
            })
        }),
        "servidor" => con_demo(app, move |c| pantallas::servidor::abrir(&a, &c)),
        "usuarios" => con_demo(app, move |c| {
            pantallas::usuarios::abrir(&a, &c);
            // Con una cuenta elegida, para que se vea el editor.
            let a2 = a.clone();
            despues(2500, move || pantallas::usuarios::elegir_primera(&a2, &c));
        }),
        "busqueda" => con_demo(app, move |c| {
            con_catalogo(c, move |_| pantallas::busqueda::abrir_con(&a, "ped"));
        }),
        "historial" => con_demo(app, move |c| {
            con_catalogo(c, move |c| {
                let e = pantallas::editor::abrir(&a, Some(c), SQL_TIENDA);
                e.ejecutar_todo();
                let a2 = a.clone();
                despues(900, move || pantallas::historial::abrir(&a2));
            })
        }),
        otra => eprintln!("dbcontroler: pantalla desconocida para la captura: {otra}"),
    }
}

/// Dibuja la ventana (sobre un fondo que imita un fondo de escritorio, para
/// que el cristal se aprecie) y la guarda en PNG.
pub fn guardar_png(ventana: &gtk::ApplicationWindow, dialogo: Option<&gtk::Window>, ruta: &Path) -> Result<()> {
    let ancho = ventana.width();
    let alto = ventana.height();
    anyhow::ensure!(ancho > 0 && alto > 0, "la ventana todavía no tiene tamaño");
    let (w, h) = (ancho as f32, alto as f32);
    let instantanea = gtk::Snapshot::new();
    let rect = graphene::Rect::new(0.0, 0.0, w, h);
    let rgba = |r: f32, g: f32, b: f32, a: f32| gdk::RGBA::new(r, g, b, a);
    instantanea.append_linear_gradient(
        &rect,
        &graphene::Point::new(0.0, 0.0),
        &graphene::Point::new(w, h),
        &[
            gsk::ColorStop::new(0.0, rgba(0.19, 0.13, 0.33, 1.0)),
            gsk::ColorStop::new(0.5, rgba(0.10, 0.12, 0.24, 1.0)),
            gsk::ColorStop::new(1.0, rgba(0.07, 0.20, 0.30, 1.0)),
        ],
    );
    instantanea.append_radial_gradient(
        &rect,
        &graphene::Point::new(w * 0.78, h * 0.22),
        w * 0.35,
        w * 0.35,
        0.0,
        1.0,
        &[gsk::ColorStop::new(0.0, rgba(0.80, 0.50, 0.85, 0.55)), gsk::ColorStop::new(1.0, rgba(0.80, 0.50, 0.85, 0.0))],
    );
    instantanea.append_radial_gradient(
        &rect,
        &graphene::Point::new(w * 0.15, h * 0.85),
        w * 0.30,
        w * 0.30,
        0.0,
        1.0,
        &[gsk::ColorStop::new(0.0, rgba(0.35, 0.65, 0.95, 0.45)), gsk::ColorStop::new(1.0, rgba(0.35, 0.65, 0.95, 0.0))],
    );
    let pintura = gtk::WidgetPaintable::new(Some(ventana));
    pintura.snapshot(&instantanea, f64::from(w), f64::from(h));
    // Ventanas emergentes (autocompletado, menús) que estén a la vista.
    for (p, x, y) in emergentes(ventana) {
        let (pw, ph) = (p.width() as f32, p.height() as f32);
        if pw <= 0.0 || ph <= 0.0 {
            continue;
        }
        instantanea.save();
        instantanea.translate(&graphene::Point::new(x, y));
        gtk::WidgetPaintable::new(Some(&p)).snapshot(&instantanea, f64::from(pw), f64::from(ph));
        instantanea.restore();
    }
    if let Some(d) = dialogo {
        instantanea.append_color(&rgba(0.0, 0.0, 0.0, 0.35), &rect);
        let (dw, dh) = (d.width() as f32, d.height() as f32);
        instantanea.save();
        instantanea.translate(&graphene::Point::new(((w - dw) / 2.0).max(0.0), ((h - dh) / 2.0).max(0.0)));
        gtk::WidgetPaintable::new(Some(d)).snapshot(&instantanea, f64::from(dw), f64::from(dh));
        instantanea.restore();
    }
    let nodo = instantanea.to_node().context("la ventana no ha dibujado nada")?;
    let renderizador = ventana.renderer().context("la ventana no tiene renderizador")?;
    let textura = renderizador.render_texture(&nodo, Some(&rect));
    if let Some(carpeta) = ruta.parent() {
        std::fs::create_dir_all(carpeta).with_context(|| format!("no se pudo crear {}", carpeta.display()))?;
    }
    textura.save_to_png(ruta).with_context(|| format!("no se pudo escribir {}", ruta.display()))?;
    Ok(())
}

/// Popovers visibles dentro de la ventana con su posición en ella.
fn emergentes(ventana: &gtk::ApplicationWindow) -> Vec<(gtk::Popover, f32, f32)> {
    let mut r = Vec::new();
    fn recorrer(w: &gtk::Widget, ventana: &gtk::Widget, r: &mut Vec<(gtk::Popover, f32, f32)>) {
        let mut h = w.first_child();
        while let Some(x) = h {
            if let Some(p) = x.downcast_ref::<gtk::Popover>() {
                if p.is_visible()
                    && let Some(hijo) = p.child()
                    && let Some(b) = hijo.compute_bounds(ventana)
                {
                    // El contenido está dentro del marco del popover.
                    let margen = (p.width() as f32 - b.width()) / 2.0;
                    r.push((p.clone(), b.x() - margen.max(0.0), b.y() - margen.max(0.0)));
                }
            } else {
                recorrer(&x, ventana, r);
            }
            h = x.next_sibling();
        }
    }
    let raiz = ventana.upcast_ref::<gtk::Widget>();
    recorrer(raiz, raiz, &mut r);
    r
}
