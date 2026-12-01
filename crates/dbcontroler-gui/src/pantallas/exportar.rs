//! Exportar una tabla o el resultado completo de una consulta a CSV, JSON,
//! JSON por líneas, Excel o sentencias INSERT. Va en streaming a un
//! archivo temporal que se renombra al terminar (no pasa por memoria).

use std::cell::Cell;
use std::rc::Rc;

use dbcontroler_motor::fachada::OrigenExportacion;
use dbcontroler_motor::transferencia::{Formato, OpcionesExportacion};
use gtk4 as gtk;
use gtk4::prelude::*;

use crate::app::{App, ConexionUi};
use crate::formato;
use crate::widgets::{self, TipoAviso};

const FORMATOS: [(Formato, &str, &str, &str); 5] = [
    (Formato::Csv, "CSV", "x-office-spreadsheet-symbolic", "Hojas de cálculo y otras herramientas"),
    (Formato::Excel, "Excel", "x-office-spreadsheet-symbolic", "Libro .xlsx con una hoja"),
    (Formato::Json, "JSON", "text-x-generic-symbolic", "Una lista de objetos"),
    (Formato::JsonLineas, "JSON por líneas", "text-x-generic-symbolic", "Un objeto por línea"),
    (Formato::SqlInsert, "INSERT", "text-x-script-symbolic", "Sentencias para cargar en otra base"),
];

/// Abre el diálogo de exportación (una consulta, en la base de la conexión).
pub fn abrir(app: &Rc<App>, c: &Rc<ConexionUi>, origen: OrigenExportacion, nombre_base: &str) {
    abrir_en(app, c, origen, nombre_base, None);
}

/// Abre el diálogo de exportación. `base`: en la que se ejecuta la consulta
/// (la de la pestaña); una tabla se lee siempre de la suya.
pub fn abrir_en(app: &Rc<App>, c: &Rc<ConexionUi>, origen: OrigenExportacion, nombre_base: &str, base: Option<String>) {
    let cuerpo = widgets::vbox(14);
    let que = match &origen {
        OrigenExportacion::Tabla(o) => format!("Tabla «{}» completa ({})", o.ref_tabla().completo(), c.descripcion_en(c.base_de(o).as_deref())),
        OrigenExportacion::Consulta(sql) => format!("Resultado completo de: {}", formato::recortar(sql, 80)),
    };
    cuerpo.append(&widgets::parrafo(&que, &["dim"]));
    let elegido = Rc::new(Cell::new(0usize));
    let rejilla = gtk::FlowBox::new();
    rejilla.set_selection_mode(gtk::SelectionMode::None);
    rejilla.set_max_children_per_line(3);
    rejilla.set_column_spacing(8);
    rejilla.set_row_spacing(8);
    let mut primero: Option<gtk::ToggleButton> = None;
    for (i, (_, nombre, icono, texto)) in FORMATOS.iter().enumerate() {
        let b = widgets::opcion(icono, nombre, texto);
        if let Some(p) = &primero {
            b.set_group(Some(p));
        } else {
            b.set_active(true);
            primero = Some(b.clone());
        }
        let e = elegido.clone();
        b.connect_toggled(move |b| {
            if b.is_active() {
                e.set(i);
            }
        });
        rejilla.insert(&b, -1);
    }
    cuerpo.append(&rejilla);
    let separador = widgets::desplegable(&["Coma (,)", "Punto y coma (;)", "Tabulador"], 0);
    cuerpo.append(&widgets::fila_ajuste("Separador CSV", "El punto y coma es el que espera Excel en español.", &separador));
    let cabecera = gtk::Switch::new();
    cabecera.set_active(true);
    cuerpo.append(&widgets::fila_ajuste("Fila de cabecera", "Nombres de las columnas en la primera línea (CSV).", &cabecera));
    let bom = gtk::Switch::new();
    cuerpo.append(&widgets::fila_ajuste("Marca BOM", "Ayuda a Excel a reconocer UTF-8.", &bom));
    let (a, c2, nombre) = (app.clone(), c.clone(), nombre_base.to_string());
    widgets::dialogo(app.ventana.upcast_ref(), "Exportar", &cuerpo, &[("Cancelar", "cristal"), ("Elegir el archivo…", "principal")], move |r, v| {
        if r != Some(1) {
            return true;
        }
        let (formato, _, _, _) = FORMATOS[elegido.get()];
        let mut op = OpcionesExportacion::new(formato, c2.dialecto());
        op.csv.separador = match separador.selected() {
            1 => b';',
            2 => b'\t',
            _ => b',',
        };
        op.csv.cabecera = cabecera.is_active();
        op.csv.bom = bom.is_active();
        op.json_legible = true;
        if let OrigenExportacion::Tabla(o) = &origen {
            // Los INSERT del archivo, sin la base: se cargarán en otra.
            op.tabla_insert = Some(o.ref_tabla().sin_base());
            op.hoja = o.nombre.chars().take(31).collect();
        }
        let dialogo = gtk::FileDialog::new();
        dialogo.set_title("Exportar a…");
        dialogo.set_initial_name(Some(&format!("{nombre}.{}", formato.extension())));
        let (a, c, origen, base) = (a.clone(), c2.clone(), origen.clone(), base.clone());
        dialogo.save(Some(v), gtk::gio::Cancellable::NONE, move |r| {
            let Ok(f) = r else { return };
            let Some(ruta) = f.path() else { return };
            lanzar(&a, &c, origen.clone(), op.clone(), ruta, base.clone());
        });
        true
    });
}

fn lanzar(app: &Rc<App>, c: &Rc<ConexionUi>, origen: OrigenExportacion, op: OpcionesExportacion, ruta: std::path::PathBuf, base: Option<String>) {
    c.cerrar_esperas();
    let base = base.or_else(|| c.base_trabajo());
    let t = app.servicio.exportar(c.id, origen, op, ruta.clone(), base);
    let c = c.clone();
    crate::pantallas::trabajos::seguir(app, "Exportando", &ruta.clone(), t, move |a, r| match r {
        Ok(n) => a.avisos.mostrar(&format!("Exportadas {} a {}", formato::plural(n, "fila", "filas"), ruta.display()), TipoAviso::Ok),
        Err(e) => a.mostrar_error_motor("No se pudo exportar", &e, Some(&c)),
    });
}
