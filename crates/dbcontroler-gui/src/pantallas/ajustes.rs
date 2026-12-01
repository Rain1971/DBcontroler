//! Ajustes: tema, opacidad del cristal, fuente del editor, autocompletado,
//! formato, resultados, comprobaciones activas y atajos de teclado.

use std::any::Any;
use std::rc::Rc;

use gtk4 as gtk;
use gtk4::prelude::*;

use crate::acciones;
use crate::app::{App, Pestana};
use crate::preferencias::{OPACIDAD_MAX, OPACIDAD_MIN, Tema};
use crate::validaciones;
use crate::widgets;

/// Fuente del editor cuando no se ha elegido otra: la monoespaciada de
/// `estilo.css` (13 px, unos 10 puntos).
const FUENTE_EDITOR_DEFECTO: &str = "Monospace 10";

pub struct PestanaAjustes {
    raiz: gtk::ScrolledWindow,
}

impl Pestana for PestanaAjustes {
    fn raiz(&self) -> gtk::Widget {
        self.raiz.clone().upcast()
    }
    fn titulo(&self) -> String {
        "Ajustes".into()
    }
    fn icono(&self) -> &'static str {
        "emblem-system-symbolic"
    }
    fn como_any(&self) -> &dyn Any {
        self
    }
}

fn interruptor(app: &Rc<App>, valor: bool, f: fn(&mut crate::preferencias::Preferencias, bool)) -> gtk::Switch {
    let s = gtk::Switch::new();
    s.set_active(valor);
    let a = Rc::downgrade(app);
    s.connect_active_notify(move |s| {
        if let Some(a) = a.upgrade() {
            let v = s.is_active();
            a.cambiar_prefs(|p| f(p, v));
        }
    });
    s
}

/// Abre (o muestra) la pestaña de ajustes.
pub fn abrir(app: &Rc<App>) {
    if let Some(p) = app.pestanas().into_iter().find(|p| p.como_any().is::<PestanaAjustes>()) {
        app.mostrar_pestana(&p.raiz());
        return;
    }
    let prefs = app.prefs.borrow().clone();
    let contenido = widgets::vbox(18);
    contenido.add_css_class("ajustes");
    contenido.set_margin_top(18);
    contenido.set_margin_start(24);
    contenido.set_margin_end(24);
    contenido.set_margin_bottom(24);
    let (cab, _, _) = widgets::cabecera("Ajustes", "Los cambios se aplican y se guardan al momento.");
    contenido.append(&cab);
    // Dos columnas si caben; una sola en ventanas estrechas.
    let columnas = gtk::FlowBox::new();
    columnas.set_selection_mode(gtk::SelectionMode::None);
    columnas.set_homogeneous(true);
    columnas.set_max_children_per_line(2);
    columnas.set_column_spacing(18);
    columnas.set_row_spacing(18);
    let izq = widgets::vbox(18);
    let der = widgets::vbox(18);
    izq.set_valign(gtk::Align::Start);
    der.set_valign(gtk::Align::Start);
    columnas.insert(&izq, -1);
    columnas.insert(&der, -1);
    contenido.append(&columnas);

    // Apariencia.
    let t = widgets::tarjeta(14);
    t.append(&widgets::etiqueta("Apariencia", &["titulo-tarjeta"]));
    let tema = widgets::desplegable(&Tema::TODOS.iter().map(|t| t.nombre()).collect::<Vec<_>>(), Tema::TODOS.iter().position(|t| *t == prefs.tema).unwrap_or(0) as u32);
    {
        let a = Rc::downgrade(app);
        tema.connect_selected_notify(move |d| {
            if let Some(a) = a.upgrade() {
                let t = Tema::TODOS[d.selected() as usize];
                a.cambiar_prefs(|p| p.tema = t);
            }
        });
    }
    t.append(&widgets::fila_ajuste("Tema", "«Como el sistema» sigue al escritorio (GNOME, KDE o el portal de Hyprland).", &tema));
    let opacidad = gtk::Scale::with_range(gtk::Orientation::Horizontal, OPACIDAD_MIN, OPACIDAD_MAX, 0.01);
    opacidad.set_value(prefs.opacidad_efectiva());
    opacidad.set_size_request(220, -1);
    {
        let a = Rc::downgrade(app);
        opacidad.connect_value_changed(move |s| {
            if let Some(a) = a.upgrade() {
                let v = s.value();
                a.cambiar_prefs(|p| p.opacidad = Some(v));
            }
        });
    }
    t.append(&widgets::fila_ajuste(
        "Opacidad del cristal",
        "En Hyprland el compositor desenfoca lo que hay detrás; en GNOME conviene más opacidad para leer bien.",
        &opacidad,
    ));
    let fuente = gtk::FontDialogButton::new(Some(gtk::FontDialog::new()));
    // Sin fuente propia se enseña la que usa de verdad el editor (la
    // monoespaciada de la hoja de estilo), no la de la interfaz.
    let efectiva = if prefs.fuente_editor.is_empty() { FUENTE_EDITOR_DEFECTO } else { prefs.fuente_editor.as_str() };
    fuente.set_font_desc(&gtk::pango::FontDescription::from_string(efectiva));
    {
        let a = Rc::downgrade(app);
        fuente.connect_font_desc_notify(move |b| {
            if let (Some(a), Some(fd)) = (a.upgrade(), b.font_desc()) {
                let t = fd.to_string();
                a.cambiar_prefs(|p| p.fuente_editor = t);
            }
        });
    }
    t.append(&widgets::fila_ajuste("Fuente del editor", "Una monoespaciada como JetBrains Mono.", &fuente));
    izq.append(&t);

    // Editor.
    let t = widgets::tarjeta(14);
    t.append(&widgets::etiqueta("Editor y ayuda", &["titulo-tarjeta"]));
    t.append(&widgets::fila_ajuste("Autocompletar al escribir", "Si no, solo con Ctrl+Espacio.", &interruptor(app, prefs.autocompletado_auto, |p, v| p.autocompletado_auto = v)));
    t.append(&widgets::fila_ajuste("Alias automáticos", "Al completar una tabla añade un alias corto (pedidos p).", &interruptor(app, prefs.alias_automaticos, |p, v| p.alias_automaticos = v)));
    t.append(&widgets::fila_ajuste("Palabras clave en mayúsculas", "Al completar y al formatear.", &interruptor(app, prefs.palabras_mayusculas, |p, v| p.palabras_mayusculas = v)));
    t.append(&widgets::fila_ajuste("Comas al principio de línea", "Al formatear.", &interruptor(app, prefs.comas_delante, |p, v| p.comas_delante = v)));
    let sangria = gtk::SpinButton::with_range(0.0, 8.0, 1.0);
    sangria.set_value(f64::from(prefs.sangria));
    {
        let a = Rc::downgrade(app);
        sangria.connect_value_changed(move |s| {
            if let Some(a) = a.upgrade() {
                let v = s.value() as u8;
                a.cambiar_prefs(|p| p.sangria = v);
            }
        });
    }
    t.append(&widgets::fila_ajuste("Sangría", "Espacios por nivel al formatear (0 = tabulador).", &sangria));
    t.append(&widgets::fila_ajuste("Explicar los errores", "Abre el panel de ayuda con la explicación cuando falla una sentencia.", &interruptor(app, prefs.ayuda_errores, |p, v| p.ayuda_errores = v)));
    izq.append(&t);

    // Resultados.
    let t = widgets::tarjeta(14);
    t.append(&widgets::etiqueta("Resultados", &["titulo-tarjeta"]));
    let limite = gtk::SpinButton::with_range(0.0, 1_000_000.0, 100.0);
    limite.set_value(prefs.limite_filas as f64);
    {
        let a = Rc::downgrade(app);
        limite.connect_value_changed(move |s| {
            if let Some(a) = a.upgrade() {
                let v = s.value() as u64;
                a.cambiar_prefs(|p| p.limite_filas = v);
            }
        });
    }
    t.append(&widgets::fila_ajuste("Filas por consulta", "Las que se piden de una vez; con «Cargar más» se piden otras tantas (0 = todas).", &limite));
    let lote = gtk::SpinButton::with_range(50.0, 10_000.0, 50.0);
    lote.set_value(prefs.tamano_lote as f64);
    {
        let a = Rc::downgrade(app);
        lote.connect_value_changed(move |s| {
            if let Some(a) = a.upgrade() {
                let v = s.value() as usize;
                a.cambiar_prefs(|p| p.tamano_lote = v);
            }
        });
    }
    t.append(&widgets::fila_ajuste("Tamaño del lote", "Filas que llegan juntas del servidor.", &lote));
    let memoria = gtk::SpinButton::with_range(64.0, 65_536.0, 64.0);
    memoria.set_value(prefs.memoria_max_mib as f64);
    {
        let a = Rc::downgrade(app);
        memoria.connect_value_changed(move |s| {
            if let Some(a) = a.upgrade() {
                let v = s.value() as u64;
                a.cambiar_prefs(|p| p.memoria_max_mib = v);
            }
        });
    }
    t.append(&widgets::fila_ajuste("Memoria máxima (MiB)", "Al superarla se deja de leer y se ofrece exportar a un archivo.", &memoria));
    izq.append(&t);

    // Comprobaciones.
    let t = widgets::tarjeta(10);
    t.append(&widgets::etiqueta("Comprobaciones del SQL", &["titulo-tarjeta"]));
    t.append(&widgets::parrafo("Avisos que el editor subraya mientras escribe. Las sentencias peligrosas se confirman siempre.", &["dim", "pequeno"]));
    for (codigo, nombre, descripcion) in validaciones::CODIGOS {
        let n = validaciones::nombre_codigo(codigo).to_string();
        let activo = !prefs.validaciones_desactivadas.contains(&n);
        let s = gtk::Switch::new();
        s.set_active(activo);
        let a = Rc::downgrade(app);
        s.connect_active_notify(move |s| {
            if let Some(a) = a.upgrade() {
                let (n, v) = (n.clone(), s.is_active());
                a.cambiar_prefs(|p| {
                    p.validaciones_desactivadas.retain(|x| *x != n);
                    if !v {
                        p.validaciones_desactivadas.push(n);
                    }
                });
            }
        });
        t.append(&widgets::fila_ajuste(nombre, descripcion, &s));
    }
    der.append(&t);

    // Atajos.
    let t = widgets::tarjeta(8);
    t.append(&widgets::etiqueta("Atajos de teclado", &["titulo-tarjeta"]));
    t.append(&widgets::parrafo("Formato de GTK: <Control><Shift>e, F5, <Alt>Home… Déjelo vacío para quitarlo.", &["dim", "pequeno"]));
    for (nombre, descripcion, _) in acciones::ACCIONES {
        let e = gtk::Entry::new();
        e.add_css_class("atajo-entrada");
        e.set_text(&acciones::atajo(&prefs.atajos, nombre));
        e.set_tooltip_text(Some(&acciones::legible(&acciones::atajo(&prefs.atajos, nombre))));
        let a = Rc::downgrade(app);
        e.connect_changed(move |e| {
            let Some(a) = a.upgrade() else { return };
            let t = e.text().trim().to_string();
            if !acciones::valido(&t) {
                e.add_css_class("error");
                return;
            }
            e.remove_css_class("error");
            e.set_tooltip_text(Some(&acciones::legible(&t)));
            a.cambiar_prefs(|p| {
                p.atajos.insert(nombre.to_string(), t);
            });
            a.aplicar_atajos();
        });
        t.append(&widgets::fila_ajuste(descripcion, "", &e));
    }
    let restaurar = widgets::boton("Volver a los atajos de serie", Some("edit-undo-symbolic"), "cristal");
    {
        let a = Rc::downgrade(app);
        restaurar.connect_clicked(move |_| {
            if let Some(a) = a.upgrade() {
                a.cambiar_prefs(|p| p.atajos.clear());
                a.aplicar_atajos();
                a.avisos.mostrar("Atajos de serie restaurados (se verán al volver a abrir Ajustes)", widgets::TipoAviso::Ok);
            }
        });
    }
    restaurar.set_halign(gtk::Align::End);
    t.append(&restaurar);
    der.append(&t);

    let raiz = gtk::ScrolledWindow::new();
    raiz.set_hscrollbar_policy(gtk::PolicyType::Never);
    raiz.set_child(Some(&contenido));
    app.anadir_pestana(Rc::new(PestanaAjustes { raiz }));
}

/// Lista de atajos en un diálogo.
pub fn mostrar_atajos(app: &Rc<App>) {
    let prefs = app.prefs.borrow().clone();
    let g = gtk::Grid::new();
    g.set_column_spacing(18);
    g.set_row_spacing(6);
    // Solo las acciones que tienen atajo (las demás se lo pueden poner en
    // Ajustes).
    let con_atajo: Vec<(String, &str)> =
        acciones::ACCIONES.iter().map(|(n, d, _)| (acciones::atajo(&prefs.atajos, n), *d)).filter(|(a, _)| !a.is_empty()).collect();
    for (i, (atajo, descripcion)) in con_atajo.iter().enumerate() {
        let a = widgets::etiqueta(&acciones::legible(atajo), &["atajo"]);
        a.set_halign(gtk::Align::Start);
        g.attach(&a, 0, i as i32, 1, 1);
        g.attach(&widgets::etiqueta(descripcion, &[]), 1, i as i32, 1, 1);
    }
    let extra = [("Esc", "Cancelar la ejecución (en el editor)"), ("Ctrl+0", "Poner NULL en la celda"), ("Supr", "Marcar las filas para borrar"), ("Ctrl+Mayús+C", "Copiar las filas como TSV")];
    for (i, (a, d)) in extra.iter().enumerate() {
        let r = (con_atajo.len() + i) as i32;
        let l = widgets::etiqueta(a, &["atajo"]);
        l.set_halign(gtk::Align::Start);
        g.attach(&l, 0, r, 1, 1);
        g.attach(&widgets::etiqueta(d, &[]), 1, r, 1, 1);
    }
    widgets::dialogo(app.ventana.upcast_ref(), "Atajos de teclado", &g, &[("Cerrar", "principal")], |_, _| true);
}
