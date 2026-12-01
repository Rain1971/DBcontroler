//! Panel del servidor: versión, usuario y base, tamaño, sesiones abiertas y
//! las tablas más grandes (con un gráfico de barras).

use std::any::Any;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use dbcontroler_motor::Motor;
use dbcontroler_motor::fachada::IdConexion;
use dbcontroler_motor::introspeccion::{ObjetoResumen, TipoObjeto};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::{App, ConexionUi, Pestana};
use crate::dibujo;
use crate::estilo::Paleta;
use crate::formato;
use crate::widgets;

pub struct PestanaServidor {
    app: Weak<App>,
    raiz: gtk::Box,
    c: Rc<ConexionUi>,
    cifras: gtk::Box,
    sesiones: gtk::Box,
    grandes: gtk::DrawingArea,
    lista_grandes: RefCell<Vec<(String, f64, String)>>,
}

/// Consulta de sesiones de cada motor.
pub fn sql_sesiones(m: Motor) -> Option<&'static str> {
    match m {
        Motor::Postgres => Some(
            "SELECT pid AS \"PID\", usename AS \"Usuario\", datname AS \"Base\", client_addr::text AS \"Cliente\", state AS \"Estado\", \
             to_char(now() - query_start, 'HH24:MI:SS') AS \"Duración\", left(query, 120) AS \"Consulta\" \
             FROM pg_stat_activity WHERE backend_type = 'client backend' ORDER BY query_start",
        ),
        Motor::MySql | Motor::MariaDb => Some(
            "SELECT ID AS `Id`, USER AS `Usuario`, HOST AS `Cliente`, DB AS `Base`, COMMAND AS `Orden`, TIME AS `Segundos`, \
             STATE AS `Estado`, LEFT(INFO, 120) AS `Consulta` FROM information_schema.PROCESSLIST ORDER BY TIME DESC",
        ),
        Motor::SqlServer => Some(
            "SELECT session_id AS [Sesión], login_name AS [Usuario], host_name AS [Equipo], DB_NAME(database_id) AS [Base], \
             status AS [Estado], cpu_time AS [CPU (ms)], memory_usage AS [Memoria] FROM sys.dm_exec_sessions WHERE is_user_process = 1",
        ),
        Motor::Sqlite => None,
    }
}

pub fn abrir(app: &Rc<App>, c: &Rc<ConexionUi>) {
    for p in app.pestanas() {
        if let Some(s) = p.como_any().downcast_ref::<PestanaServidor>()
            && s.c.id == c.id
        {
            app.mostrar_pestana(&p.raiz());
            return;
        }
    }
    let raiz = widgets::vbox(14);
    raiz.set_margin_top(14);
    raiz.set_margin_start(18);
    raiz.set_margin_end(18);
    raiz.set_margin_bottom(14);
    let (cab, _, acciones) = widgets::cabecera(&format!("Servidor de «{}»", c.perfil.nombre), &c.perfil.destino_legible());
    let refrescar = widgets::boton("Refrescar", Some("view-refresh-symbolic"), "cristal");
    if dbcontroler_motor::sql::usuarios::admite(c.dialecto()) {
        let usuarios = widgets::boton("Usuarios y permisos", Some("system-users-symbolic"), "cristal");
        let (a, c2) = (Rc::downgrade(app), c.clone());
        usuarios.connect_clicked(move |_| {
            if let Some(a) = a.upgrade() {
                crate::pantallas::usuarios::abrir(&a, &c2);
            }
        });
        acciones.append(&usuarios);
    }
    acciones.append(&refrescar);
    raiz.append(&cab);
    let cifras = widgets::hbox(12);
    cifras.set_homogeneous(true);
    raiz.append(&cifras);
    let cuerpo = widgets::hbox(14);
    cuerpo.set_vexpand(true);
    let t1 = widgets::tarjeta(8);
    t1.set_hexpand(true);
    t1.append(&widgets::etiqueta("Tablas más grandes", &["titulo-tarjeta"]));
    let grandes = gtk::DrawingArea::new();
    grandes.set_vexpand(true);
    grandes.set_content_height(300);
    t1.append(&grandes);
    let t2 = widgets::tarjeta(8);
    t2.set_hexpand(true);
    t2.append(&widgets::etiqueta("Sesiones", &["titulo-tarjeta"]));
    let sesiones = widgets::vbox(6);
    sesiones.set_vexpand(true);
    t2.append(&sesiones);
    cuerpo.append(&t1);
    cuerpo.append(&t2);
    raiz.append(&cuerpo);
    let p = Rc::new(PestanaServidor { app: Rc::downgrade(app), raiz, c: c.clone(), cifras, sesiones, grandes, lista_grandes: RefCell::new(Vec::new()) });
    let yo = Rc::downgrade(&p);
    p.grandes.set_draw_func(move |a, cr, w, h| {
        if let Some(p) = yo.upgrade() {
            dibujar_barras(cr, f64::from(w), f64::from(h), &p.lista_grandes.borrow(), &Paleta::de(a));
        }
    });
    let yo = Rc::downgrade(&p);
    refrescar.connect_clicked(move |_| {
        if let Some(p) = yo.upgrade() {
            p.cargar();
        }
    });
    app.anadir_pestana(p.clone());
    p.cargar();
}

fn cifra(valor: &str, texto: &str) -> gtk::Box {
    let t = widgets::tarjeta(2);
    let v = widgets::etiqueta(valor, &["cifra", "servidor"]);
    v.set_ellipsize(gtk::pango::EllipsizeMode::End);
    t.append(&v);
    t.append(&widgets::etiqueta(texto, &["cifra-texto"]));
    t.set_tooltip_text(Some(valor));
    t
}

impl PestanaServidor {
    fn cargar(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let c = self.c.clone();
        widgets::vaciar(&self.cifras);
        let info = c.info.borrow().clone();
        self.cifras.append(&cifra(&formato::recortar(&info.version_texto, 40), &format!("{} · versión {}.{}", c.motor().nombre(), info.version.0, info.version.1)));
        self.cifras.append(&cifra(if info.usuario.is_empty() { "—" } else { &info.usuario }, "usuario"));
        // La base de la conexión (en MySQL y MariaDB, la del perfil o la del
        // último USE al conectar; en SQLite, el archivo).
        let base = match c.motor() {
            Motor::Sqlite => info.base_actual.clone().map(|b| b.rsplit('/').next().unwrap_or(&b).to_string()),
            _ => c.base_trabajo(),
        };
        self.cifras.append(&cifra(base.as_deref().unwrap_or("—"), "base de la conexión"));
        let tam = cifra("…", "tamaño total");
        self.cifras.append(&tam);
        let num = cifra("…", if matches!(c.motor(), Motor::MySql | Motor::MariaDb | Motor::SqlServer) { "bases de datos" } else { "esquemas" });
        self.cifras.append(&num);
        let poner = |t: &gtk::Box, v: &str| {
            if let Some(l) = t.first_child().and_downcast::<gtk::Label>() {
                l.set_text(v);
            }
        };
        // Tamaño y número de bases.
        let pb = app.servicio.bases_de_datos(c.id);
        let (tam2, num2) = (tam.clone(), num.clone());
        glib::spawn_future_local(async move {
            match pb.await {
                Ok(b) => {
                    let total: u64 = b.iter().filter_map(|x| x.tamano_bytes).sum();
                    poner(&tam2, &if total > 0 { formato::tamano(total) } else { "—".into() });
                    poner(&num2, &formato::numero(b.iter().filter(|x| !x.es_sistema).count() as u64));
                }
                Err(_) => {
                    poner(&tam2, "—");
                    poner(&num2, "—");
                }
            }
        });
        // Tablas más grandes.
        let po = app.servicio.objetos(c.id, c.ambito_catalogo(), vec![TipoObjeto::Tabla]);
        let yo = self.clone();
        let motor = c.motor();
        glib::spawn_future_local(async move {
            let Ok(mut lista) = po.await else { return };
            let clave = |o: &ObjetoResumen| o.tamano_bytes.map(|b| b as f64).or(o.filas_aprox.map(|f| f as f64)).unwrap_or(0.0);
            lista.sort_by(|a, b| clave(b).partial_cmp(&clave(a)).unwrap_or(std::cmp::Ordering::Equal));
            let datos = lista
                .iter()
                .take(10)
                .map(|o| {
                    let texto = match (o.tamano_bytes, o.filas_aprox) {
                        (Some(b), Some(f)) => format!("{} · ~{} filas", formato::tamano(b), formato::compacto(f as f64)),
                        (Some(b), None) => formato::tamano(b),
                        (None, Some(f)) => format!("~{} filas", formato::compacto(f as f64)),
                        _ => String::new(),
                    };
                    // Con el esquema: dos tablas con el mismo nombre en
                    // esquemas distintos no se confunden.
                    let nombre = match (&o.objeto.esquema, motor) {
                        (Some(e), Motor::Postgres | Motor::SqlServer) => format!("{e}.{}", o.objeto.nombre),
                        _ => o.objeto.nombre.clone(),
                    };
                    (nombre, clave(o), texto)
                })
                .collect();
            *yo.lista_grandes.borrow_mut() = datos;
            yo.grandes.queue_draw();
        });
        // Sesiones.
        widgets::vaciar(&self.sesiones);
        match sql_sesiones(c.motor()) {
            None => {
                self.sesiones.append(&widgets::vacio(
                    "computer-symbolic",
                    "SQLite no tiene sesiones",
                    "Es un archivo local: solo lo usan los programas de este equipo que lo abren.",
                    None,
                ));
            }
            Some(sql) => {
                self.sesiones.append(&widgets::rueda());
                let yo = self.clone();
                glib::spawn_future_local(async move {
                    let Some(app) = yo.app.upgrade() else { return };
                    let r = crate::pantallas::ejecutar_interno(&app, &yo.c, sql, false, Some(500), None).await;
                    widgets::vaciar(&yo.sesiones);
                    match r {
                        Ok(r) if r.errores.is_empty() => {
                            if let Some((cols, filas)) = r.conjuntos.into_iter().next() {
                                let n = filas.len() as u64;
                                let cab: Vec<&str> = cols.iter().map(|c| c.nombre.as_str()).collect();
                                let filas = filas.iter().map(|f| f.iter().map(|v| if v.es_nulo() { String::new() } else { v.mostrar() }).collect()).collect();
                                yo.sesiones.append(&widgets::etiqueta(&formato::plural(n, "sesión abierta", "sesiones abiertas"), &["tenue"]));
                                yo.sesiones.append(&widgets::tabla_textos(&cab, filas));
                            }
                        }
                        Ok(r) => yo.sesiones.append(&widgets::caja_mensaje("caja-error", "dialog-error-symbolic", &r.errores.join("\n"))),
                        Err(e) => yo.sesiones.append(&widgets::caja_mensaje("caja-error", "dialog-error-symbolic", &e.to_string())),
                    }
                });
            }
        }
    }
}

fn dibujar_barras(cr: &gtk::cairo::Context, w: f64, h: f64, datos: &[(String, f64, String)], p: &Paleta) {
    if datos.is_empty() {
        dibujo::color4(cr, p.tenue);
        dibujo::texto_centrado(cr, w / 2.0, h / 2.0, "Sin tablas o sin estadísticas", "Sans 10");
        return;
    }
    let max = datos.iter().map(|d| d.1).fold(0.0_f64, f64::max).max(1.0);
    let alto = ((h - 10.0) / datos.len() as f64).min(34.0);
    let izq = 150.0;
    for (i, (n, v, t)) in datos.iter().enumerate() {
        let y = 6.0 + i as f64 * alto;
        dibujo::color(cr, p.texto, 0.9);
        dibujo::texto_ancho(cr, 4.0, y + alto / 2.0 - 8.0, n, "Sans 10", izq - 12.0);
        let ancho = ((w - izq - 10.0) * v / max).max(3.0);
        let c = dibujo::calor(v / max);
        let g = gtk::cairo::LinearGradient::new(izq, 0.0, izq + ancho, 0.0);
        g.add_color_stop_rgba(0.0, p.azul.0, p.azul.1, p.azul.2, 0.9);
        g.add_color_stop_rgba(1.0, c.0, c.1, c.2, 0.9);
        let _ = cr.set_source(&g);
        dibujo::redondeado(cr, izq, y + 4.0, ancho, alto - 10.0, 5.0);
        let _ = cr.fill();
        dibujo::color(cr, p.texto, 0.75);
        let (tw, _) = dibujo::medir(cr, t, "Sans 9");
        let x = if izq + ancho + tw + 8.0 < w { izq + ancho + 6.0 } else { izq + 6.0 };
        dibujo::texto(cr, x, y + alto / 2.0 - 7.0, t, "Sans 9");
    }
}

impl Pestana for PestanaServidor {
    fn raiz(&self) -> gtk::Widget {
        self.raiz.clone().upcast()
    }
    fn titulo(&self) -> String {
        format!("Servidor · {}", self.c.perfil.nombre)
    }
    fn icono(&self) -> &'static str {
        "utilities-system-monitor-symbolic"
    }
    fn conexion(&self) -> Option<IdConexion> {
        Some(self.c.id)
    }
    fn accion(&self, nombre: &str) -> bool {
        if nombre != "refrescar" {
            return false;
        }
        let Some(app) = self.app.upgrade() else { return false };
        if let Some(p) = app.pestana_como::<PestanaServidor>(&self.raiz.clone().upcast()) {
            p.cargar();
        }
        true
    }
    fn como_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hay_consulta_de_sesiones_para_los_servidores() {
        for m in Motor::TODOS {
            assert_eq!(sql_sesiones(m).is_some(), m != Motor::Sqlite);
        }
    }
}
