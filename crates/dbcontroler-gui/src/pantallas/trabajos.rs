//! Trabajos largos: importar un archivo a una tabla, volcar a SQL y
//! restaurar desde SQL. Mientras corren se ve una tarjeta flotante abajo a
//! la derecha con un anillo de progreso, la fase y un botón para cancelar;
//! al terminar se enseña un informe.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use dbcontroler_motor::fachada::Trabajo;
use dbcontroler_motor::introspeccion::RefObjeto;
use dbcontroler_motor::perfil::Entorno;
use dbcontroler_motor::transferencia::{self, AlFallarFila, Formato, MuestraImportacion, OpcionesCsv, OpcionesImportacion, PlanImportacion};
use dbcontroler_motor::volcado::{InformeVolcado, OpcionesRestauracion, OpcionesVolcado};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::{App, ConexionUi};
use crate::formato;
use crate::widgets::{self, Anillo, TipoAviso};

// ──────────────────────────── Tarjeta de progreso ────────────────────────────

/// Contenedor de las tarjetas de trabajos (se crea la primera vez).
fn contenedor(app: &App) -> Option<gtk::Box> {
    let capa = app.ventana.child().and_downcast::<gtk::Overlay>()?;
    let mut h = capa.first_child();
    while let Some(w) = h {
        if w.widget_name() == "trabajos" {
            return w.downcast().ok();
        }
        h = w.next_sibling();
    }
    let b = widgets::vbox(8);
    b.set_widget_name("trabajos");
    b.set_halign(gtk::Align::End);
    b.set_valign(gtk::Align::End);
    b.set_margin_bottom(30);
    capa.add_overlay(&b);
    Some(b)
}

/// Sigue un trabajo con una tarjeta de progreso y llama a `al_fin` con el
/// resultado.
pub fn seguir<T: 'static>(
    app: &Rc<App>,
    titulo: &str,
    archivo: &Path,
    t: Trabajo<T>,
    al_fin: impl FnOnce(&Rc<App>, Result<T, dbcontroler_motor::Error>) + 'static,
) {
    let Trabajo { progreso, cancelacion, fin } = t;
    let tarjeta = widgets::hbox(14);
    tarjeta.add_css_class("dock");
    tarjeta.set_size_request(380, -1);
    let anillo = Anillo::new(46);
    tarjeta.append(&anillo.widget);
    let textos = widgets::vbox(2);
    textos.set_hexpand(true);
    textos.append(&widgets::etiqueta(titulo, &["trabajo-titulo"]));
    let fase = widgets::etiqueta("Empezando…", &["trabajo-fase"]);
    textos.append(&fase);
    let datos = widgets::etiqueta("", &["trabajo-datos"]);
    textos.append(&datos);
    let nombre = archivo.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let ruta = widgets::etiqueta(&nombre, &["trabajo-archivo"]);
    ruta.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    ruta.set_tooltip_text(Some(&archivo.display().to_string()));
    textos.append(&ruta);
    tarjeta.append(&textos);
    let boton = widgets::boton_icono("process-stop-symbolic", "Cancelar");
    boton.set_valign(gtk::Align::Center);
    tarjeta.append(&boton);
    {
        let c = cancelacion.clone();
        let f = fase.clone();
        boton.connect_clicked(move |b| {
            c.cancelar();
            f.set_text("Cancelando…");
            b.set_sensitive(false);
        });
    }
    let Some(caja) = contenedor(app) else { return };
    caja.append(&tarjeta);
    {
        let (fase, datos, anillo) = (fase.clone(), datos.clone(), anillo.clone());
        glib::spawn_future_local(async move {
            while let Ok(p) = progreso.recv().await {
                fase.set_text(&p.fase);
                let mut t = match p.total {
                    Some(total) if total > 0 => {
                        anillo.set_fraccion(Some(p.hecho as f64 / total as f64));
                        format!("{} de {}", formato::numero(p.hecho), formato::numero(total))
                    }
                    _ => formato::numero(p.hecho),
                };
                if let Some(d) = p.detalle {
                    t.push_str(" · ");
                    t.push_str(&d);
                }
                datos.set_text(&t);
            }
        });
    }
    let a = app.clone();
    glib::spawn_future_local(async move {
        let r = fin.await;
        anillo.terminar(r.is_ok());
        fase.set_text(if r.is_ok() { "Terminado" } else { "No ha terminado" });
        boton.set_sensitive(true);
        boton.set_icon_name("window-close-symbolic");
        boton.set_tooltip_text(Some("Cerrar"));
        let (caja2, tarjeta2) = (caja.clone(), tarjeta.clone());
        boton.connect_clicked(move |_| {
            if tarjeta2.parent().is_some() {
                caja2.remove(&tarjeta2);
            }
        });
        let (caja3, tarjeta3) = (caja.clone(), tarjeta.clone());
        glib::timeout_add_local_once(Duration::from_secs(8), move || {
            if tarjeta3.parent().is_some() {
                caja3.remove(&tarjeta3);
            }
        });
        al_fin(&a, r);
    });
}

/// Texto de un informe de volcado o restauración.
fn texto_informe(i: &InformeVolcado) -> String {
    let mut t = format!(
        "{} · {} · {} · {}",
        formato::plural(i.objetos, "objeto", "objetos"),
        formato::plural(i.filas, "fila", "filas"),
        formato::plural(i.sentencias, "sentencia", "sentencias"),
        formato::tamano(i.bytes)
    );
    if !i.errores.is_empty() {
        t.push_str(&format!("\n\n{}:\n", formato::plural(i.errores.len() as u64, "error", "errores")));
        for (n, e) in i.errores.iter().take(12) {
            t.push_str(&format!("• sentencia {n}: {e}\n"));
        }
        if i.errores.len() > 12 {
            t.push_str("…");
        }
    }
    t
}

// ──────────────────────────── Importar ────────────────────────────

/// Nombre corto de un tipo deducido.
fn nombre_tipo(t: dbcontroler_motor::TipoLogico) -> &'static str {
    use dbcontroler_motor::TipoLogico as T;
    match t {
        T::Booleano => "sí/no",
        T::Entero => "entero",
        T::Decimal | T::Real => "número",
        T::Fecha => "fecha",
        T::Hora => "hora",
        T::FechaHora | T::FechaHoraZona => "fecha y hora",
        T::Json => "JSON",
        T::Uuid => "UUID",
        T::Binario => "binario",
        _ => "texto",
    }
}

/// Normaliza un nombre para emparejar columnas («Fecha alta» = `fecha_alta`).
pub fn clave_nombre(n: &str) -> String {
    n.chars()
        .filter_map(|c| {
            let c = match c {
                'á' | 'à' | 'ä' | 'Á' => 'a',
                'é' | 'è' | 'ë' | 'É' => 'e',
                'í' | 'ì' | 'ï' | 'Í' => 'i',
                'ó' | 'ò' | 'ö' | 'Ó' => 'o',
                'ú' | 'ù' | 'ü' | 'Ú' => 'u',
                'ñ' | 'Ñ' => 'n',
                c => c,
            };
            if c.is_alphanumeric() { Some(c.to_ascii_lowercase()) } else { None }
        })
        .collect()
}

/// Para cada columna destino, la del archivo con el mismo nombre (o la de la
/// misma posición si el archivo no tiene cabecera reconocible).
pub fn emparejar(destino: &[String], archivo: &[String]) -> Vec<Option<usize>> {
    let claves: Vec<String> = archivo.iter().map(|x| clave_nombre(x)).collect();
    let alguna = destino.iter().any(|d| claves.contains(&clave_nombre(d)));
    destino
        .iter()
        .enumerate()
        .map(|(i, d)| {
            if alguna {
                claves.iter().position(|c| *c == clave_nombre(d))
            } else if i < archivo.len() {
                Some(i)
            } else {
                None
            }
        })
        .collect()
}

/// Importa un archivo (CSV, JSON, JSON por líneas o Excel) a una tabla.
pub fn importar(app: &Rc<App>, c: &Rc<ConexionUi>, tabla: RefObjeto) {
    if c.perfil.solo_lectura {
        app.avisos.mostrar("La conexión es de solo lectura", TipoAviso::Error);
        return;
    }
    let dialogo = gtk::FileDialog::new();
    dialogo.set_title(&format!("Importar a «{}»", tabla.nombre));
    let filtro = gtk::FileFilter::new();
    filtro.set_name(Some("Datos (CSV, JSON, Excel)"));
    for p in ["*.csv", "*.tsv", "*.txt", "*.json", "*.jsonl", "*.ndjson", "*.xlsx", "*.xls", "*.ods"] {
        filtro.add_pattern(p);
    }
    let filtros = gtk::gio::ListStore::new::<gtk::FileFilter>();
    filtros.append(&filtro);
    dialogo.set_filters(Some(&filtros));
    let (a, c) = (app.clone(), c.clone());
    dialogo.open(Some(&app.ventana), gtk::gio::Cancellable::NONE, move |r| {
        let Ok(f) = r else { return };
        let Some(ruta) = f.path() else { return };
        leer_muestra(&a, &c, tabla.clone(), ruta);
    });
}

fn leer_muestra(app: &Rc<App>, c: &Rc<ConexionUi>, tabla: RefObjeto, ruta: PathBuf) {
    let Some(formato_archivo) = Formato::por_extension(&ruta) else {
        app.avisos.mostrar("Formato de archivo no reconocido", TipoAviso::Error);
        return;
    };
    let opciones = OpcionesImportacion { formato: formato_archivo, csv: OpcionesCsv::default(), hoja: None, saltar: 0, binario: Default::default() };
    let (a, c) = (app.clone(), c.clone());
    let r2 = ruta.clone();
    let op2 = opciones.clone();
    glib::spawn_future_local(async move {
        // Leer la muestra no debe bloquear la interfaz.
        let r = gtk::gio::spawn_blocking(move || transferencia::muestra(&r2, &op2, 20)).await;
        match r {
            Ok(Ok(m)) => {
                // Las columnas del destino, de su base (no del catálogo de la
                // base de la conexión, que puede tener otra con el mismo
                // nombre o no tenerla).
                let p = a.servicio.detalle_tabla(c.id, tabla.clone());
                let columnas = match p.await {
                    Ok(d) => d.columnas.into_iter().filter(|x| x.generada.is_none()).map(|x| x.nombre).collect(),
                    Err(e) => {
                        a.mostrar_error_motor(&format!("No se pudo leer la tabla «{}»", tabla.ref_tabla().completo()), &e, Some(&c));
                        return;
                    }
                };
                dialogo_importar(&a, &c, tabla, ruta, opciones, m, columnas)
            }
            Ok(Err(e)) => a.mostrar_error_motor("No se pudo leer el archivo", &e, Some(&c)),
            Err(_) => a.avisos.mostrar("No se pudo leer el archivo", TipoAviso::Error),
        }
    });
}

fn dialogo_importar(
    app: &Rc<App>,
    c: &Rc<ConexionUi>,
    tabla: RefObjeto,
    ruta: PathBuf,
    mut opciones: OpcionesImportacion,
    m: MuestraImportacion,
    columnas_destino: Vec<String>,
) {
    if let Some(s) = m.separador {
        opciones.csv.separador = s;
    }
    let cuerpo = widgets::vbox(14);
    cuerpo.set_size_request(640, -1);
    let cab = widgets::hbox(10);
    cab.append(&widgets::insignia("document-open-symbolic", false));
    let t = widgets::vbox(2);
    t.append(&widgets::etiqueta(&ruta.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), &["titulo-tarjeta"]));
    let mut sub = format!("{} · {} detectadas", opciones.formato.extension().to_uppercase(), formato::plural(m.columnas.len() as u64, "columna", "columnas"));
    if let Some(s) = m.separador {
        let nombre = match s {
            b';' => "punto y coma".to_string(),
            b'\t' => "tabulador".to_string(),
            b',' => "coma".to_string(),
            x => format!("«{}»", x as char),
        };
        sub.push_str(&format!(" · separador: {nombre}"));
    }
    t.append(&widgets::etiqueta(&sub, &["dim", "pequeno"]));
    cab.append(&t);
    cuerpo.append(&cab);

    cuerpo.append(&widgets::etiqueta("MUESTRA DEL ARCHIVO", &["etiqueta-seccion"]));
    let cabeceras: Vec<String> = m.columnas.iter().zip(m.tipos.iter()).map(|(n, t)| format!("{n} ({})", nombre_tipo(*t))).collect();
    let cabs: Vec<&str> = cabeceras.iter().map(String::as_str).collect();
    let filas: Vec<Vec<String>> = m.filas.iter().take(8).map(|f| f.iter().map(|v| crate::cuadricula::texto_celda(v).0).collect()).collect();
    let muestra = widgets::tabla_textos(&cabs, filas);
    muestra.set_min_content_height(150);
    cuerpo.append(&muestra);

    // Correspondencia de columnas.
    cuerpo.append(&widgets::etiqueta(&format!("COLUMNAS DE «{}»", tabla.ref_tabla().completo().to_uppercase()), &["etiqueta-seccion"]));
    let destino: Vec<String> = if columnas_destino.is_empty() { m.columnas.clone() } else { columnas_destino };
    let elegidas = emparejar(&destino, &m.columnas);
    let mut opciones_col = vec!["(dejar el valor por defecto)".to_string()];
    opciones_col.extend(m.columnas.iter().cloned());
    let ocs: Vec<&str> = opciones_col.iter().map(String::as_str).collect();
    let rejilla = gtk::Grid::new();
    rejilla.set_column_spacing(12);
    rejilla.set_row_spacing(6);
    let mut desplegables = Vec::new();
    for (i, d) in destino.iter().enumerate() {
        let l = widgets::etiqueta(d, &["monoespacio"]);
        l.set_halign(gtk::Align::End);
        rejilla.attach(&l, 0, i as i32, 1, 1);
        rejilla.attach(&widgets::icono("go-previous-symbolic", 14), 1, i as i32, 1, 1);
        let dd = widgets::desplegable(&ocs, elegidas[i].map(|x| x as u32 + 1).unwrap_or(0));
        dd.set_hexpand(true);
        rejilla.attach(&dd, 2, i as i32, 1, 1);
        desplegables.push(dd);
    }
    cuerpo.append(&rejilla);

    cuerpo.append(&widgets::etiqueta("OPCIONES", &["etiqueta-seccion"]));
    let saltar = gtk::Switch::new();
    saltar.set_active(true);
    cuerpo.append(&widgets::fila_ajuste("Saltar las filas con errores", "Se anotan en el informe. Si se desactiva, el primer error deshace todo.", &saltar));
    let vaciar = gtk::Switch::new();
    cuerpo.append(&widgets::fila_ajuste("Vaciar la tabla antes", "Borra las filas que tenga ahora la tabla.", &vaciar));
    let lote = gtk::SpinButton::with_range(1.0, 10_000.0, 100.0);
    lote.set_value(500.0);
    cuerpo.append(&widgets::fila_ajuste("Filas por lote", "Cuántas filas se insertan de una vez.", &lote));
    let produccion = c.perfil.entorno == Entorno::Produccion;
    if produccion {
        cuerpo.append(&widgets::caja_mensaje("aviso-importante", "dialog-warning-symbolic", "Esta conexión es de PRODUCCIÓN. Revise bien la tabla destino antes de importar."));
    }
    cuerpo.append(&widgets::parrafo(&format!("Destino: {} en {}.", tabla.ref_tabla().completo(), c.descripcion_en(c.base_de(&tabla).as_deref())), &["dim"]));
    let (a, c2) = (app.clone(), c.clone());
    widgets::dialogo(app.ventana.upcast_ref(), &format!("Importar a «{}»", tabla.nombre), &cuerpo, &[("Cancelar", "cristal"), ("Importar", "principal")], move |r, _| {
        if r != Some(1) {
            return true;
        }
        let correspondencias: Vec<(String, Option<usize>)> = destino
            .iter()
            .zip(desplegables.iter())
            .map(|(d, dd)| (d.clone(), match dd.selected() { 0 => None, x => Some(x as usize - 1) }))
            .collect();
        if correspondencias.iter().all(|x| x.1.is_none()) {
            a.avisos.mostrar("Elija al menos una columna del archivo", TipoAviso::Error);
            return false;
        }
        let plan = PlanImportacion {
            archivo: ruta.clone(),
            opciones: opciones.clone(),
            // Con la base: los INSERT y el «vaciar antes» van a esta tabla.
            destino: tabla.ref_tabla(),
            correspondencias,
            crear: None,
            vaciar: vaciar.is_active(),
            filas_por_lote: lote.value() as usize,
            al_fallar: if saltar.is_active() { AlFallarFila::Saltar } else { AlFallarFila::Detener },
        };
        let lanzar = {
            let (a, c, ruta, nombre) = (a.clone(), c2.clone(), ruta.clone(), tabla.nombre.clone());
            move || {
                c.cerrar_esperas();
                let t = a.servicio.importar(c.id, plan.clone());
                let c3 = c.clone();
                let nombre = nombre.clone();
                seguir(&a, &format!("Importando a «{nombre}»"), &ruta, t, move |a, r| match r {
                    Ok(i) => {
                        let mut texto = format!("{} leídas, {} insertadas en «{nombre}».", formato::numero(i.leidas), formato::numero(i.insertadas));
                        if !i.saltadas.is_empty() {
                            texto.push_str(&format!("\n\n{} saltadas:\n", formato::plural(i.saltadas.len() as u64, "fila", "filas")));
                            for (n, motivo) in i.saltadas.iter().take(12) {
                                texto.push_str(&format!("• fila {n}: {motivo}\n"));
                            }
                        }
                        widgets::informar(a.ventana.upcast_ref(), "Importación terminada", &texto);
                        a.cargar_catalogo(&c3);
                    }
                    Err(e) => a.mostrar_error_motor("No se pudo importar", &e, Some(&c3)),
                });
            }
        };
        if vaciar.is_active() {
            widgets::confirmar(
                a.ventana.upcast_ref(),
                "Vaciar la tabla",
                &format!("Se borrarán todas las filas de «{}» antes de importar. ¿Seguir?", tabla.ref_tabla().completo()),
                "Vaciar e importar",
                true,
                lanzar,
            );
        } else {
            lanzar();
        }
        true
    });
}

// ──────────────────────────── Volcar ────────────────────────────

/// Vuelca a un archivo SQL la estructura y los datos (de todo o de un objeto).
pub fn volcar(app: &Rc<App>, c: &Rc<ConexionUi>, objeto: Option<RefObjeto>) {
    volcar_en(app, c, objeto, None);
}

/// Como [`volcar`]; sin objeto, la base `base` (`None` = la de la conexión).
pub fn volcar_en(app: &Rc<App>, c: &Rc<ConexionUi>, objeto: Option<RefObjeto>, base: Option<String>) {
    let cuerpo = widgets::vbox(14);
    let base = base.or_else(|| c.base_trabajo());
    let que = match &objeto {
        Some(o) => format!("Se vuelca la tabla «{}» ({}).", o.ref_tabla().completo(), c.descripcion_en(c.base_de(o).as_deref())),
        None => format!("Se vuelcan todas las tablas y vistas de {}.", c.descripcion_en(base.as_deref())),
    };
    cuerpo.append(&widgets::parrafo(&que, &["dim"]));
    let estructura = gtk::Switch::new();
    estructura.set_active(true);
    cuerpo.append(&widgets::fila_ajuste("Estructura", "CREATE TABLE, índices y vistas.", &estructura));
    let datos = gtk::Switch::new();
    datos.set_active(true);
    cuerpo.append(&widgets::fila_ajuste("Datos", "Las filas como sentencias INSERT.", &datos));
    let borrar = gtk::Switch::new();
    cuerpo.append(&widgets::fila_ajuste("Borrar antes", "DROP … IF EXISTS antes de cada CREATE.", &borrar));
    let transaccion = gtk::Switch::new();
    transaccion.set_active(true);
    cuerpo.append(&widgets::fila_ajuste("En una transacción", "Al restaurar, todo o nada.", &transaccion));
    let filas = gtk::SpinButton::with_range(1.0, 5000.0, 50.0);
    filas.set_value(100.0);
    cuerpo.append(&widgets::fila_ajuste("Filas por INSERT", "Más filas, archivo más compacto.", &filas));
    let nombre = match (&objeto, &base) {
        (Some(o), _) => o.nombre.clone(),
        (None, Some(b)) if c.motor() != dbcontroler_motor::Motor::Sqlite => b.clone(),
        _ => c.perfil.nombre.clone(),
    };
    let (a, c2) = (app.clone(), c.clone());
    widgets::dialogo(app.ventana.upcast_ref(), "Volcar a SQL", &cuerpo, &[("Cancelar", "cristal"), ("Elegir el archivo…", "principal")], move |r, v| {
        if r != Some(1) {
            return true;
        }
        if !estructura.is_active() && !datos.is_active() {
            a.avisos.mostrar("Elija la estructura, los datos o las dos cosas", TipoAviso::Error);
            return false;
        }
        let base = OpcionesVolcado {
            objetos: objeto.clone().into_iter().collect(),
            estructura: estructura.is_active(),
            datos: datos.is_active(),
            borrar_antes: borrar.is_active(),
            filas_por_insert: filas.value() as usize,
            transaccion: transaccion.is_active(),
            destino: PathBuf::new(),
            base: base.clone(),
        };
        let fd = gtk::FileDialog::new();
        fd.set_title("Volcar a…");
        let fecha = chrono::Local::now().format("%Y%m%d");
        fd.set_initial_name(Some(&format!("{}-{fecha}.sql", nombre.replace([' ', '/'], "_"))));
        let (a, c) = (a.clone(), c2.clone());
        fd.save(Some(v), gtk::gio::Cancellable::NONE, move |r| {
            let Ok(f) = r else { return };
            let Some(ruta) = f.path() else { return };
            let mut op = base.clone();
            op.destino = ruta.clone();
            c.cerrar_esperas();
            let t = a.servicio.volcar(c.id, op);
            let c3 = c.clone();
            seguir(&a, "Volcando a SQL", &ruta, t, move |a, r| match r {
                Ok(i) => {
                    let tipo = if i.errores.is_empty() { TipoAviso::Ok } else { TipoAviso::Error };
                    a.avisos.mostrar(&format!("Volcado terminado: {}", formato::plural(i.filas, "fila", "filas")), tipo);
                    if !i.errores.is_empty() {
                        widgets::informar(a.ventana.upcast_ref(), "Volcado con errores", &texto_informe(&i));
                    }
                }
                Err(e) => a.mostrar_error_motor("No se pudo volcar", &e, Some(&c3)),
            });
        });
        true
    });
}

// ──────────────────────────── Restaurar ────────────────────────────

/// Ejecuta un archivo SQL (un volcado) en la conexión, en su base.
pub fn restaurar(app: &Rc<App>, c: &Rc<ConexionUi>) {
    restaurar_en(app, c, None);
}

/// Ejecuta un archivo SQL (un volcado) en la base `base` (`None` = la de la
/// conexión): el volcado no lleva la base.
pub fn restaurar_en(app: &Rc<App>, c: &Rc<ConexionUi>, base: Option<String>) {
    if c.perfil.solo_lectura {
        app.avisos.mostrar("La conexión es de solo lectura", TipoAviso::Error);
        return;
    }
    let fd = gtk::FileDialog::new();
    fd.set_title("Restaurar desde un archivo SQL");
    let filtro = gtk::FileFilter::new();
    filtro.set_name(Some("Archivos SQL"));
    filtro.add_pattern("*.sql");
    let filtros = gtk::gio::ListStore::new::<gtk::FileFilter>();
    filtros.append(&filtro);
    fd.set_filters(Some(&filtros));
    let (a, c) = (app.clone(), c.clone());
    let base = base.or_else(|| c.base_trabajo());
    fd.open(Some(&app.ventana), gtk::gio::Cancellable::NONE, move |r| {
        let Ok(f) = r else { return };
        let Some(ruta) = f.path() else { return };
        confirmar_restaurar(&a, &c, ruta, base.clone());
    });
}

fn confirmar_restaurar(app: &Rc<App>, c: &Rc<ConexionUi>, ruta: PathBuf, base: Option<String>) {
    let cuerpo = widgets::vbox(14);
    let fila = widgets::hbox(8);
    fila.append(&crate::iconos::motor(c.motor(), 20));
    // Dónde se restaura.
    fila.append(&widgets::etiqueta(&c.descripcion_en(base.as_deref()), &["titulo-tarjeta"]));
    if c.perfil.entorno != Entorno::Ninguno {
        fila.append(&widgets::chip_entorno(c.perfil.entorno));
    }
    cuerpo.append(&fila);
    let tam = std::fs::metadata(&ruta).map(|m| m.len()).unwrap_or(0);
    cuerpo.append(&widgets::parrafo(&format!("Se ejecutarán las sentencias de «{}» ({}).", ruta.display(), formato::tamano(tam)), &["dim"]));
    let continuar = gtk::Switch::new();
    cuerpo.append(&widgets::fila_ajuste("Seguir si una sentencia falla", "Los errores se anotan en el informe.", &continuar));
    let transaccion = gtk::Switch::new();
    transaccion.set_active(true);
    cuerpo.append(&widgets::fila_ajuste("En una transacción", "Todo o nada (donde el motor lo permite).", &transaccion));
    let produccion = c.perfil.entorno == Entorno::Produccion;
    let entrada = gtk::Entry::new();
    if produccion {
        cuerpo.append(&widgets::caja_mensaje(
            "aviso-importante",
            "dialog-warning-symbolic",
            "Esta conexión es de PRODUCCIÓN. Un volcado puede borrar y volver a crear tablas.",
        ));
        cuerpo.append(&widgets::parrafo(&format!("Escriba «{}» para confirmar.", c.perfil.nombre), &["error-texto"]));
        cuerpo.append(&entrada);
    }
    let (a, c2) = (app.clone(), c.clone());
    widgets::dialogo(app.ventana.upcast_ref(), "Restaurar desde SQL", &cuerpo, &[("Cancelar", "cristal"), ("Restaurar", "peligro")], move |r, _| {
        if r != Some(1) {
            return true;
        }
        if produccion && entrada.text().trim() != c2.perfil.nombre {
            entrada.add_css_class("error");
            return false;
        }
        let op = OpcionesRestauracion { origen: ruta.clone(), continuar_si_falla: continuar.is_active(), transaccion: transaccion.is_active(), base: base.clone() };
        c2.cerrar_esperas();
        let t = a.servicio.restaurar(c2.id, op);
        let c3 = c2.clone();
        seguir(&a, "Restaurando", &ruta, t, move |a, r| {
            match r {
                Ok(i) if i.errores.is_empty() => a.avisos.mostrar(&format!("Restaurado: {}", formato::plural(i.sentencias, "sentencia", "sentencias")), TipoAviso::Ok),
                Ok(i) => widgets::informar(a.ventana.upcast_ref(), "Restauración con errores", &texto_informe(&i)),
                Err(e) => a.mostrar_error_motor("No se pudo restaurar", &e, Some(&c3)),
            }
            a.cargar_catalogo(&c3);
            if let Some(n) = a.navegador.borrow().as_ref() {
                n.refrescar();
            }
        });
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nombres_parecidos() {
        assert_eq!(clave_nombre("Fecha alta"), "fechaalta");
        assert_eq!(clave_nombre("fecha_alta"), "fechaalta");
        assert_eq!(clave_nombre("País"), "pais");
    }

    #[test]
    fn emparejar_columnas() {
        let destino = vec!["id".to_string(), "nombre".into(), "pais".into(), "alta".into()];
        let archivo = vec!["País".to_string(), "Nombre".into(), "ID".into()];
        assert_eq!(emparejar(&destino, &archivo), vec![Some(2), Some(1), Some(0), None]);
        // Sin ningún nombre en común se empareja por posición.
        let archivo = vec!["columna_1".to_string(), "columna_2".into()];
        assert_eq!(emparejar(&destino, &archivo), vec![Some(0), Some(1), None, None]);
    }
}
