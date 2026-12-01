//! Pantallas y pestañas de la aplicación, y ayudas que comparten.

pub mod ajustes;
pub mod asistente;
pub mod busqueda;
pub mod conexion;
pub mod constructor;
pub mod dbeaver;
pub mod diagrama;
pub mod disenador;
pub mod editor;
pub mod exportar;
pub mod historial;
pub mod inicio;
pub mod plan;
pub mod servidor;
pub mod tabla;
pub mod trabajos;
pub mod usuarios;

use std::rc::Rc;
use std::sync::Arc;

use dbcontroler_motor::ejecucion::{Cupo, EventoEjecucion, OrigenPeticion, Peticion};
use dbcontroler_motor::perfil::Entorno;
use dbcontroler_motor::{Columna, Fila};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::{App, ConexionUi};
use crate::widgets::{self, TipoAviso};

/// Lo que devuelve una ejecución interna (paneles, borrar tablas…).
#[derive(Default)]
pub struct ResultadoInterno {
    pub conjuntos: Vec<(Arc<[Columna]>, Vec<Fila>)>,
    pub errores: Vec<String>,
    pub afectadas: u64,
    pub transaccion_abierta: bool,
}

/// Ejecuta un SQL y recoge todos sus resultados (como mucho `limite` filas
/// por conjunto). Para consultas pequeñas de la propia interfaz. Se ejecuta
/// en `base` (la del objeto sobre el que actúa) o, sin ella, en la de la
/// conexión: nunca donde la haya dejado un USE de una pestaña.
pub async fn ejecutar_interno(
    app: &App,
    c: &ConexionUi,
    sql: &str,
    confirmada: bool,
    limite: Option<u64>,
    base: Option<String>,
) -> Result<ResultadoInterno, dbcontroler_motor::Error> {
    c.cerrar_esperas();
    let mut p = Peticion::new(sql);
    p.origen = OrigenPeticion::Interna;
    p.confirmada = confirmada;
    p.base = base.or_else(|| c.base_trabajo());
    let cupo = limite.map(Cupo::con).unwrap_or_else(Cupo::ilimitado);
    let p_base = p.base.clone();
    let e = app.servicio.ejecutar(c.id, p, cupo);
    let mut r = ResultadoInterno::default();
    while let Ok(ev) = e.eventos.recv().await {
        match ev {
            EventoEjecucion::Columnas { columnas, .. } => r.conjuntos.push((columnas, Vec::new())),
            EventoEjecucion::Filas { filas, .. } => {
                if let Some(u) = r.conjuntos.last_mut() {
                    u.1.extend(filas);
                }
            }
            EventoEjecucion::EsperandoCupo { .. } => e.cupo.cerrar(),
            EventoEjecucion::FinSentencia(s) => {
                r.afectadas += s.afectadas.unwrap_or(0);
                if let Some(err) = s.error {
                    let t = dbcontroler_motor::sql::errores::traducir(c.dialecto(), &err, Some(&c.catalogo_de(p_base.as_deref())));
                    r.errores.push(format!("{}: {}", t.titulo, t.original.mensaje));
                }
            }
            _ => {}
        }
    }
    let fin = e.fin.await?;
    r.transaccion_abierta = fin.transaccion_abierta;
    c.transaccion.set(fin.transaccion_abierta);
    Ok(r)
}

/// Pide confirmación de una sentencia peligrosa (en producción hay que
/// escribir el nombre del objeto) y la ejecuta en la base `base` (la del
/// objeto), que es la que enseña el diálogo.
pub fn ejecutar_peligrosa(
    app: &Rc<App>,
    c: &Rc<ConexionUi>,
    sql: &str,
    titulo: &str,
    nombre: &str,
    base: Option<String>,
    al_terminar: Option<Rc<dyn Fn()>>,
) {
    let cuerpo = widgets::vbox(12);
    let fila = widgets::hbox(8);
    fila.append(&crate::iconos::motor(c.motor(), 20));
    fila.append(&widgets::etiqueta(&c.descripcion_en(base.as_deref()), &["titulo-tarjeta"]));
    if c.perfil.entorno != Entorno::Ninguno {
        fila.append(&widgets::chip_entorno(c.perfil.entorno));
    }
    cuerpo.append(&fila);
    cuerpo.append(&widgets::caja_mensaje(
        "aviso-importante",
        "dialog-warning-symbolic",
        "Esta sentencia destruye datos y no se puede deshacer salvo que esté dentro de una transacción. Revísela antes de seguir.",
    ));
    let codigo = widgets::etiqueta(sql, &["monoespacio"]);
    codigo.set_selectable(true);
    codigo.set_wrap(true);
    cuerpo.append(&codigo);
    let produccion = c.perfil.entorno == Entorno::Produccion;
    let entrada = gtk::Entry::new();
    if produccion {
        cuerpo.append(&widgets::parrafo(&format!("La conexión es de producción. Escriba «{nombre}» para confirmar."), &["error-texto"]));
        cuerpo.append(&entrada);
    }
    let (a, c2, sql, nombre) = (app.clone(), c.clone(), sql.to_string(), nombre.to_string());
    widgets::dialogo(app.ventana.upcast_ref(), titulo, &cuerpo, &[("Cancelar", "cristal"), ("Ejecutar", "peligro")], move |r, _| {
        if r != Some(1) {
            return true;
        }
        if produccion && entrada.text().trim() != nombre {
            entrada.add_css_class("error");
            return false;
        }
        let (a, c, sql, al, base) = (a.clone(), c2.clone(), sql.clone(), al_terminar.clone(), base.clone());
        glib::spawn_future_local(async move {
            match ejecutar_interno(&a, &c, &sql, true, Some(0), base).await {
                Ok(r) if r.errores.is_empty() => {
                    a.avisos.mostrar("Hecho", TipoAviso::Ok);
                    if let Some(f) = al {
                        f();
                    }
                }
                Ok(r) => a.avisos.mostrar(&r.errores.join("\n"), TipoAviso::Error),
                Err(e) => a.mostrar_error_motor("No se pudo ejecutar", &e, Some(&c)),
            }
            a.actualizar_estado();
        });
        true
    });
}
