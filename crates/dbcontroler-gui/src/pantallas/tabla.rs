//! Vista de una tabla o vista: datos editables (filtro WHERE, orden en el
//! servidor, «cargar más»), columnas, índices, claves foráneas,
//! restricciones y disparadores, DDL y diseñador.
//!
//! También la edición en línea compartida con los resultados del editor:
//! «Revisar cambios» enseña el SQL que se ejecutará y «Guardar» aplica el
//! lote en una transacción; en producción se confirma y, si se borran
//! filas, hay que escribir el nombre de la tabla.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use dbcontroler_motor::edicion;
use dbcontroler_motor::ejecucion::{Cupo, EventoEjecucion, OrigenPeticion, Peticion};
use dbcontroler_motor::fachada::{IdConexion, OrigenExportacion};
use dbcontroler_motor::introspeccion::{DetalleTabla, RefObjeto, TipoObjeto};
use dbcontroler_motor::perfil::Entorno;
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::{App, ConexionUi, Pestana};
use crate::cuadricula::{Cuadricula, Edicion};
use crate::editor::EditorSql;
use crate::formato;
use crate::widgets::{self, TipoAviso};

pub struct PestanaTabla {
    app: Weak<App>,
    raiz: gtk::Box,
    c: Rc<ConexionUi>,
    objeto: RefObjeto,
    detalle: RefCell<Option<DetalleTabla>>,
    pila: gtk::Stack,
    cuadricula: Rc<Cuadricula>,
    filtro: gtk::Entry,
    orden: RefCell<Option<(String, bool)>>,
    estado: gtk::Label,
    mas: gtk::Revealer,
    cupo: RefCell<Option<Cupo>>,
    guardar: gtk::Button,
    deshacer: gtk::Button,
    rowid: Cell<bool>,
    estructura: gtk::Box,
    indices: gtk::Box,
    foraneas: gtk::Box,
    otros: gtk::Box,
    ddl: Rc<EditorSql>,
    diseno: gtk::Box,
}

/// Abre la tabla (o muestra su pestaña si ya está abierta) en una página:
/// `datos`, `columnas`, `indices`, `foraneas`, `otros`, `ddl` o `diseno`.
pub fn abrir(app: &Rc<App>, c: &Rc<ConexionUi>, o: RefObjeto, pagina: &str) {
    // Siempre con su base (SQL Server y PostgreSQL): los datos, la edición y
    // el diseño van a esa base aunque la sesión esté en otra, y la misma
    // tabla no se abre dos veces por llegar con la base o sin ella.
    let o = c.con_base(o, None);
    for p in app.pestanas() {
        if let Some(t) = p.como_any().downcast_ref::<PestanaTabla>()
            && t.c.id == c.id
            && t.objeto == o
        {
            app.mostrar_pestana(&p.raiz());
            t.pila.set_visible_child_name(pagina);
            return;
        }
    }
    let t = PestanaTabla::new(app, c, o, pagina);
    app.anadir_pestana(t.clone());
    t.cargar();
}

impl PestanaTabla {
    fn new(app: &Rc<App>, c: &Rc<ConexionUi>, objeto: RefObjeto, pagina: &str) -> Rc<PestanaTabla> {
        let raiz = widgets::vbox(0);
        let cab = widgets::hbox(10);
        cab.add_css_class("barra-herramientas");
        let icono = if objeto.tipo == TipoObjeto::Tabla { "view-grid-symbolic" } else { "view-reveal-symbolic" };
        cab.append(&widgets::icono(icono, 18));
        let nombre = nombre_visible(c, &objeto);
        let titulo = widgets::etiqueta(&nombre, &["titulo-tarjeta"]);
        titulo.set_tooltip_text(Some(&format!("{} · {}", objeto.ref_tabla().completo(), c.descripcion_en(c.base_de(&objeto).as_deref()))));
        cab.append(&titulo);
        let estado = widgets::etiqueta("", &["dim", "pequeno", "numero"]);
        estado.set_ellipsize(gtk::pango::EllipsizeMode::End);
        estado.set_hexpand(true);
        cab.append(&estado);
        let pila = gtk::Stack::new();
        pila.set_transition_type(gtk::StackTransitionType::Crossfade);
        let selector = gtk::StackSwitcher::new();
        selector.set_stack(Some(&pila));
        cab.append(&selector);
        raiz.append(&cab);

        // Datos.
        let cuadricula = Cuadricula::new(c.dialecto());
        *cuadricula.tabla_insert.borrow_mut() = Some(objeto.ref_tabla());
        let barra = widgets::hbox(6);
        barra.add_css_class("barra-herramientas");
        barra.append(&widgets::etiqueta("WHERE", &["acento", "monoespacio"]));
        let filtro = widgets::entrada("", "condición, p. ej. columna = valor   (Intro para aplicar)");
        filtro.add_css_class("monoespacio");
        filtro.set_hexpand(true);
        barra.append(&filtro);
        let refrescar = widgets::boton_icono("view-refresh-symbolic", "Volver a leer (F5)");
        let nueva = widgets::boton_icono("list-add-symbolic", "Fila nueva");
        let borrar = widgets::boton_icono("list-remove-symbolic", "Marcar para borrar las filas elegidas (Supr)");
        let deshacer = widgets::boton("Deshacer", Some("edit-undo-symbolic"), "cristal");
        let guardar = widgets::boton("Guardar cambios", Some("document-save-symbolic"), "principal");
        let exportar = widgets::boton_icono("document-save-as-symbolic", "Exportar la tabla");
        deshacer.set_sensitive(false);
        guardar.set_sensitive(false);
        for b in [&refrescar, &nueva, &borrar] {
            barra.append(b);
        }
        barra.append(&deshacer);
        barra.append(&guardar);
        barra.append(&exportar);
        let mas = gtk::Revealer::new();
        let caja_mas = widgets::hbox(8);
        caja_mas.add_css_class("caja-info");
        caja_mas.set_margin_start(8);
        caja_mas.set_margin_end(8);
        caja_mas.set_margin_bottom(6);
        caja_mas.append(&widgets::etiqueta("Hay más filas en el servidor.", &[]));
        caja_mas.append(&widgets::relleno());
        let cargar = widgets::boton("Cargar más", Some("go-down-symbolic"), "cristal");
        let todo = widgets::boton("Cargar todo", Some("go-bottom-symbolic"), "cristal");
        caja_mas.append(&cargar);
        caja_mas.append(&todo);
        mas.set_child(Some(&caja_mas));
        let datos = widgets::vbox(0);
        datos.append(&barra);
        datos.append(&cuadricula.raiz);
        datos.append(&mas);
        cuadricula.raiz.set_vexpand(true);
        pila.add_titled(&datos, Some("datos"), "Datos");

        let pagina_caja = |titulo: &str, nombre: &str| {
            let b = widgets::vbox(10);
            b.set_margin_top(10);
            b.set_margin_start(12);
            b.set_margin_end(12);
            b.set_margin_bottom(12);
            let s = widgets::desplazable(&b);
            pila.add_titled(&s, Some(nombre), titulo);
            b
        };
        let estructura = pagina_caja("Columnas", "columnas");
        let indices = pagina_caja("Índices", "indices");
        let foraneas = pagina_caja("Relaciones", "foraneas");
        let otros = pagina_caja("Restricciones", "otros");
        let ddl = EditorSql::new(c.dialecto());
        ddl.vista.set_editable(false);
        let pag_ddl = widgets::vbox(0);
        let barra_ddl = widgets::hbox(6);
        barra_ddl.add_css_class("barra-herramientas");
        barra_ddl.append(&widgets::relleno());
        let copiar_ddl = widgets::boton("Copiar", Some("edit-copy-symbolic"), "cristal");
        let editor_ddl = widgets::boton("Abrir en el editor", Some("document-edit-symbolic"), "cristal");
        barra_ddl.append(&copiar_ddl);
        barra_ddl.append(&editor_ddl);
        pag_ddl.append(&barra_ddl);
        pag_ddl.append(&ddl.raiz);
        pila.add_titled(&pag_ddl, Some("ddl"), "DDL");
        let diseno = widgets::vbox(0);
        if objeto.tipo == TipoObjeto::Tabla {
            pila.add_titled(&diseno, Some("diseno"), "Diseño");
        }
        pila.set_vexpand(true);
        raiz.append(&pila);
        pila.set_visible_child_name(pagina);

        let t = Rc::new(PestanaTabla {
            app: Rc::downgrade(app),
            raiz,
            c: c.clone(),
            objeto,
            detalle: RefCell::new(None),
            pila,
            cuadricula,
            filtro,
            orden: RefCell::new(None),
            estado,
            mas,
            cupo: RefCell::new(None),
            guardar: guardar.clone(),
            deshacer: deshacer.clone(),
            rowid: Cell::new(false),
            estructura,
            indices,
            foraneas,
            otros,
            ddl,
            diseno,
        });
        let a = |f: fn(&Rc<PestanaTabla>)| {
            let yo = Rc::downgrade(&t);
            move |_: &gtk::Button| {
                if let Some(t) = yo.upgrade() {
                    f(&t);
                }
            }
        };
        refrescar.connect_clicked(a(|t| t.cargar_datos()));
        nueva.connect_clicked(a(|t| {
            if t.cuadricula.editable() {
                t.cuadricula.anadir_fila_nueva();
            } else {
                t.avisar_no_editable();
            }
        }));
        borrar.connect_clicked(a(|t| {
            if t.cuadricula.editable() {
                t.cuadricula.marcar_borradas();
            } else {
                t.avisar_no_editable();
            }
        }));
        deshacer.connect_clicked(a(|t| t.cuadricula.deshacer_cambios()));
        guardar.connect_clicked(a(|t| t.guardar()));
        exportar.connect_clicked(a(|t| {
            if let Some(app) = t.app.upgrade() {
                crate::pantallas::exportar::abrir(&app, &t.c, OrigenExportacion::Tabla(t.objeto.clone()), &t.objeto.nombre);
            }
        }));
        cargar.connect_clicked(a(|t| {
            if let Some(c) = t.cupo.borrow().as_ref() {
                c.ampliar(Some(t.limite()));
            }
            t.mas.set_reveal_child(false);
        }));
        todo.connect_clicked(a(|t| {
            if let Some(c) = t.cupo.borrow().as_ref() {
                c.ampliar(None);
            }
            t.mas.set_reveal_child(false);
        }));
        copiar_ddl.connect_clicked(a(|t| widgets::copiar(&t.raiz, &t.ddl.texto())));
        editor_ddl.connect_clicked(a(|t| {
            if let Some(app) = t.app.upgrade() {
                // En la base de la tabla: el DDL no la lleva.
                crate::pantallas::editor::abrir_en(&app, Some(t.c.clone()), t.c.base_de(&t.objeto), &t.ddl.texto());
            }
        }));
        {
            let yo = Rc::downgrade(&t);
            t.filtro.connect_activate(move |_| {
                if let Some(t) = yo.upgrade() {
                    t.cargar_datos();
                }
            });
            let yo = Rc::downgrade(&t);
            *t.cuadricula.al_editar.borrow_mut() = Some(Rc::new(move || {
                if let Some(t) = yo.upgrade() {
                    let vacio = t.cuadricula.cambios.borrow().vacio();
                    t.guardar.set_sensitive(!vacio);
                    t.deshacer.set_sensitive(!vacio);
                    if !vacio {
                        t.estado.set_text(&format!("Cambios sin guardar: {}", t.cuadricula.cambios.borrow().resumen()));
                    }
                }
            }));
            let yo = Rc::downgrade(&t);
            *t.cuadricula.al_ordenar_servidor.borrow_mut() = Some(Rc::new(move |col, desc| {
                let Some(t) = yo.upgrade() else { return false };
                let Some(nombre) = t.cuadricula.columnas().get(col).map(|c| c.nombre.clone()) else { return false };
                *t.orden.borrow_mut() = Some((nombre, desc));
                let t2 = t.clone();
                glib::idle_add_local_once(move || t2.cargar_datos());
                true
            }));
        }
        t
    }

    fn limite(&self) -> u64 {
        self.app.upgrade().map(|a| a.prefs.borrow().limite_filas).filter(|l| *l > 0).unwrap_or(1000)
    }

    fn avisar_no_editable(&self) {
        if let Some(app) = self.app.upgrade() {
            app.avisos.mostrar("Esta tabla no se puede editar aquí: no tiene clave primaria ni única", TipoAviso::Info);
        }
    }

    fn cargar(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let p = app.servicio.detalle_tabla(self.c.id, self.objeto.clone());
        let yo = self.clone();
        glib::spawn_future_local(async move {
            match p.await {
                Ok(d) => {
                    yo.poner_detalle(&d);
                    *yo.detalle.borrow_mut() = Some(d);
                }
                Err(e) => yo.estado.set_text(&format!("No se pudo leer la estructura: {e}")),
            }
            yo.cargar_datos();
        });
        let p = app.servicio.ddl(self.c.id, self.objeto.clone());
        let yo = self.clone();
        glib::spawn_future_local(async move {
            match p.await {
                Ok(t) => yo.ddl.poner_texto(&t),
                Err(e) => yo.ddl.poner_texto(&format!("-- No se pudo obtener el DDL: {e}")),
            }
        });
    }

    fn poner_detalle(self: &Rc<Self>, d: &DetalleTabla) {
        let Some(app) = self.app.upgrade() else { return };
        let clave = d.clave_de_fila();
        let pk = d.clave_primaria.as_ref().map(|p| p.columnas.clone()).unwrap_or_default();
        if self.objeto.tipo == TipoObjeto::Tabla
            && let Some(clave) = clave
        {
            self.rowid.set(clave == ["rowid"]);
            self.cuadricula.poner_edicion(Some(Edicion { tabla: self.objeto.ref_tabla(), clave }));
        }
        // Columnas.
        widgets::vaciar(&self.estructura);
        if let Some(cm) = &d.resumen.comentario {
            self.estructura.append(&widgets::caja_mensaje("caja-info", "dialog-information-symbolic", cm));
        }
        let mut resumen = Vec::new();
        if let Some(f) = d.resumen.filas_aprox {
            resumen.push(format!("~{} filas", formato::compacto(f as f64)));
        }
        if let Some(b) = d.resumen.tamano_bytes {
            resumen.push(formato::tamano(b));
        }
        resumen.push(formato::plural(d.columnas.len() as u64, "columna", "columnas"));
        self.estructura.append(&widgets::etiqueta(&resumen.join(" · "), &["dim"]));
        let filas: Vec<Vec<String>> = d
            .columnas
            .iter()
            .map(|c| {
                let mut marcas = Vec::new();
                if pk.contains(&c.nombre) {
                    marcas.push("clave primaria".to_string());
                }
                if let Some(f) = d.foraneas.iter().find(|f| f.columnas.contains(&c.nombre)) {
                    marcas.push(format!("→ {}", f.destino.nombre));
                }
                if c.autoincremento {
                    marcas.push("autoincremento".into());
                }
                if let Some(g) = &c.generada {
                    marcas.push(format!("generada: {g}"));
                }
                vec![
                    c.posicion.to_string(),
                    c.nombre.clone(),
                    c.tipo_servidor.clone(),
                    if c.nulable { "sí".into() } else { "no".into() },
                    c.defecto.clone().unwrap_or_default(),
                    marcas.join(" · "),
                    c.comentario.clone().unwrap_or_default(),
                ]
            })
            .collect();
        let tabla = widgets::tabla_textos(&["#", "Nombre", "Tipo", "Nulo", "Por defecto", "Claves", "Comentario"], filas);
        tabla.set_min_content_height(300);
        self.estructura.append(&tabla);
        // Índices.
        widgets::vaciar(&self.indices);
        if d.indices.is_empty() {
            self.indices.append(&widgets::vacio("format-justify-left-symbolic", "Sin índices", "Esta tabla no tiene índices. Si filtra a menudo por una columna, un índice acelera las consultas.", None));
        } else {
            let filas = d
                .indices
                .iter()
                .map(|i| {
                    vec![
                        i.nombre.clone(),
                        i.columnas.iter().map(|c| format!("{}{}", c.expresion, if c.descendente { " DESC" } else { "" })).collect::<Vec<_>>().join(", "),
                        if i.primario { "primario".into() } else if i.unico { "único".into() } else { String::new() },
                        i.metodo.clone().unwrap_or_default(),
                        i.condicion.clone().unwrap_or_default(),
                        i.tamano_bytes.map(formato::tamano).unwrap_or_default(),
                    ]
                })
                .collect();
            let t = widgets::tabla_textos(&["Nombre", "Columnas", "Tipo", "Método", "Condición", "Tamaño"], filas);
            t.set_min_content_height(240);
            self.indices.append(&t);
        }
        // Relaciones.
        widgets::vaciar(&self.foraneas);
        self.foraneas.append(&widgets::etiqueta("ESTA TABLA APUNTA A", &["etiqueta-seccion"]));
        if d.foraneas.is_empty() {
            self.foraneas.append(&widgets::etiqueta("Ninguna clave foránea.", &["dim"]));
        }
        for f in &d.foraneas {
            self.foraneas.append(&tarjeta_foranea(&app, &self.c, f, &f.destino));
        }
        self.foraneas.append(&widgets::etiqueta("TABLAS QUE APUNTAN A ESTA", &["etiqueta-seccion"]));
        if d.referenciada_por.is_empty() {
            self.foraneas.append(&widgets::etiqueta("Ninguna.", &["dim"]));
        }
        for f in &d.referenciada_por {
            self.foraneas.append(&tarjeta_foranea(&app, &self.c, f, &f.tabla));
        }
        // Restricciones y disparadores.
        widgets::vaciar(&self.otros);
        let filas: Vec<Vec<String>> = d
            .restricciones
            .iter()
            .map(|r| {
                let tipo = match r.tipo {
                    dbcontroler_motor::introspeccion::TipoRestriccion::Unica => "Única",
                    dbcontroler_motor::introspeccion::TipoRestriccion::Comprobacion => "Comprobación",
                    _ => "Exclusión",
                };
                vec![r.nombre.clone().unwrap_or_default(), tipo.to_string(), r.columnas.join(", "), r.expresion.clone().unwrap_or_default()]
            })
            .collect();
        self.otros.append(&widgets::etiqueta("RESTRICCIONES", &["etiqueta-seccion"]));
        if filas.is_empty() {
            self.otros.append(&widgets::etiqueta("Ninguna.", &["dim"]));
        } else {
            let t = widgets::tabla_textos(&["Nombre", "Tipo", "Columnas", "Expresión"], filas);
            t.set_min_content_height(160);
            self.otros.append(&t);
        }
        self.otros.append(&widgets::etiqueta("DISPARADORES", &["etiqueta-seccion"]));
        if d.disparadores.is_empty() {
            self.otros.append(&widgets::etiqueta("Ninguno.", &["dim"]));
        }
        for x in &d.disparadores {
            let t = widgets::tarjeta(6);
            t.append(&widgets::etiqueta(&format!("{} · {} {}{}", x.nombre, x.momento, x.eventos.join(" o "), if x.activo { "" } else { " (desactivado)" }), &["titulo-tarjeta"]));
            if let Some(def) = &x.definicion {
                let l = widgets::parrafo(def, &["monoespacio", "pequeno"]);
                l.set_selectable(true);
                t.append(&l);
            }
            self.otros.append(&t);
        }
        if let Some(v) = &d.definicion_vista {
            self.otros.append(&widgets::etiqueta("DEFINICIÓN DE LA VISTA", &["etiqueta-seccion"]));
            let l = widgets::parrafo(v, &["monoespacio", "pequeno"]);
            l.set_selectable(true);
            self.otros.append(&l);
        }
        // Diseñador.
        if self.objeto.tipo == TipoObjeto::Tabla {
            widgets::vaciar(&self.diseno);
            let def = crate::pantallas::disenador::definicion_de(d, self.c.dialecto());
            let yo = Rc::downgrade(self);
            let w = crate::pantallas::disenador::vista(
                &app,
                &self.c,
                Some(def.clone()),
                def,
                Rc::new(move || {
                    if let Some(t) = yo.upgrade() {
                        t.cargar();
                    }
                }),
            );
            self.diseno.append(&w);
        }
    }

    fn cargar_datos(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        if !self.cuadricula.cambios.borrow().vacio() {
            app.avisos.mostrar("Guarde o deshaga los cambios antes de volver a leer los datos", TipoAviso::Info);
            return;
        }
        if let Some(c) = self.cupo.borrow_mut().take() {
            c.cerrar();
        }
        self.c.cerrar_esperas();
        let d = self.c.dialecto();
        let mut sql = format!("SELECT {}* FROM {}", if self.rowid.get() { "rowid, " } else { "" }, self.objeto.ref_tabla().sql(d));
        let f = self.filtro.text().trim().to_string();
        if !f.is_empty() {
            sql.push_str(&format!(" WHERE {f}"));
        }
        if let Some((col, desc)) = self.orden.borrow().as_ref() {
            sql.push_str(&format!(" ORDER BY {}{}", d.citar(col), if *desc { " DESC" } else { "" }));
        }
        let mut p = Peticion::new(sql);
        p.origen = OrigenPeticion::Datos;
        p.dividir = false;
        // El nombre ya lleva la base en SQL Server; en PostgreSQL hace falta
        // que la sesión esté en ella.
        p.base = self.c.base_de(&self.objeto);
        p.tamano_lote = app.prefs.borrow().tamano_lote;
        let cupo = Cupo::con(self.limite());
        *self.cupo.borrow_mut() = Some(cupo.clone());
        let ej = app.servicio.ejecutar(self.c.id, p, cupo);
        self.estado.set_text("Leyendo…");
        self.mas.set_reveal_child(false);
        let yo = self.clone();
        // Igual que en el editor: «Cargar todo» no puede llenar la memoria.
        let max_bytes = app.prefs.borrow().memoria_max_mib as usize * 1024 * 1024;
        glib::spawn_future_local(async move {
            let mut error = None;
            while let Ok(ev) = ej.eventos.recv().await {
                match ev {
                    EventoEjecucion::Columnas { columnas, .. } => {
                        // Ejemplo del filtro con una columna de verdad.
                        if let Some(c) = columnas.iter().find(|c| c.nombre != "rowid") {
                            let ejemplo = format!("{} = …   (Intro para aplicar)", yo.c.dialecto().citar_si_hace_falta(&c.nombre));
                            yo.filtro.set_placeholder_text(Some(&ejemplo));
                        }
                        yo.cuadricula.poner_columnas(columnas)
                    }
                    EventoEjecucion::Filas { filas, .. } => {
                        yo.cuadricula.anadir(filas);
                        if yo.cuadricula.bytes() > max_bytes {
                            ej.cupo.cerrar();
                            if let Some(app) = yo.app.upgrade() {
                                app.avisos.mostrar(
                                    "La tabla ocupa demasiada memoria: se ha dejado de leer. Filtre los datos o exporte la tabla completa a un archivo.",
                                    TipoAviso::Error,
                                );
                            }
                        }
                    }
                    EventoEjecucion::EsperandoCupo { .. } => {
                        yo.c.esperas.borrow_mut().push(ej.cupo.clone());
                        yo.mas.set_reveal_child(true);
                        yo.estado.set_text(&format!("{} cargadas (hay más)", formato::plural(yo.cuadricula.len() as u64, "fila", "filas")));
                    }
                    EventoEjecucion::FinConjunto { completo, .. } => {
                        yo.cuadricula.terminar(!completo);
                        yo.mas.set_reveal_child(false);
                    }
                    EventoEjecucion::FinSentencia(r) => {
                        if let Some(e) = r.error {
                            error = Some(e);
                        }
                    }
                    _ => {}
                }
            }
            let fin = ej.fin.await;
            let Some(app) = yo.app.upgrade() else { return };
            match (fin, error) {
                (Ok(r), None) => {
                    let filas = formato::plural(yo.cuadricula.len() as u64, "fila", "filas");
                    let mut t = format!("{filas} · {}", formato::duracion(r.duracion));
                    if yo.cuadricula.editable() {
                        t.push_str(" · doble clic para editar");
                    }
                    yo.estado.set_text(&t);
                    app.estado.poner_resultado(&filas, &formato::duracion(r.duracion));
                }
                (_, Some(e)) => {
                    let t = dbcontroler_motor::sql::errores::traducir(yo.c.dialecto(), &e, Some(&yo.c.catalogo_de(yo.c.base_de(&yo.objeto).as_deref())));
                    yo.estado.set_text(&format!("{}: {}", t.titulo, e.mensaje));
                    app.avisos.mostrar(&format!("{} {}", t.titulo, t.sugerencia.unwrap_or_default()), TipoAviso::Error);
                }
                (Err(e), None) => {
                    yo.estado.set_text("Error");
                    app.mostrar_error_motor("No se pudieron leer los datos", &e, Some(&yo.c));
                }
            }
        });
    }

    fn guardar(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let yo = Rc::downgrade(self);
        guardar_cambios(&app, &self.c, &self.cuadricula, Rc::new(move || {
            if let Some(t) = yo.upgrade() {
                t.cuadricula.deshacer_cambios();
                t.cargar_datos();
            }
        }));
    }
}

fn tarjeta_foranea(app: &Rc<App>, c: &Rc<ConexionUi>, f: &dbcontroler_motor::introspeccion::ClaveForanea, otra: &RefObjeto) -> gtk::Box {
    let t = widgets::tarjeta(4);
    let fila = widgets::hbox(10);
    fila.append(&widgets::icono("insert-link-symbolic", 18));
    let tx = widgets::vbox(2);
    tx.set_hexpand(true);
    tx.append(&widgets::etiqueta(
        &format!("{} ({}) → {} ({})", f.tabla.nombre, f.columnas.join(", "), f.destino.nombre, f.columnas_destino.join(", ")),
        &["monoespacio"],
    ));
    let mut extra = vec![f.nombre.clone().unwrap_or_else(|| "sin nombre".into())];
    if let Some(x) = &f.al_borrar {
        extra.push(format!("al borrar: {x}"));
    }
    if let Some(x) = &f.al_actualizar {
        extra.push(format!("al actualizar: {x}"));
    }
    tx.append(&widgets::etiqueta(&extra.join(" · "), &["tenue", "pequeno"]));
    fila.append(&tx);
    let ir = widgets::boton("Abrir", Some("go-next-symbolic"), "cristal");
    // Una clave foránea no sale de su base: la otra tabla es de la misma.
    let (a, c, o) = (app.clone(), c.clone(), RefObjeto { tipo: TipoObjeto::Tabla, base: otra.base.clone().or_else(|| f.tabla.base.clone()), ..otra.clone() });
    ir.connect_clicked(move |_| abrir(&a, &c, o.clone(), "datos"));
    fila.append(&ir);
    t.append(&fila);
    t
}

/// Revisa y guarda los cambios de una cuadrícula editable.
pub fn guardar_cambios(app: &Rc<App>, c: &Rc<ConexionUi>, q: &Rc<Cuadricula>, al_terminar: Rc<dyn Fn()>) {
    let lote = match q.lote() {
        Ok(l) => l,
        Err(e) => {
            app.avisos.mostrar(&e, TipoAviso::Info);
            return;
        }
    };
    let vista = edicion::vista_previa(c.dialecto(), &lote).unwrap_or_else(|e| format!("-- {e}"));
    let borra = lote.cambios.iter().any(|x| matches!(x, edicion::CambioFila::Borrar { .. }));
    let produccion = c.perfil.entorno == Entorno::Produccion;
    let cuerpo = widgets::vbox(12);
    // A qué tabla y a qué base van los cambios.
    let fila = widgets::hbox(8);
    fila.append(&crate::iconos::motor(c.motor(), 20));
    let base = lote.tabla.base.clone().or_else(|| {
        matches!(c.motor(), dbcontroler_motor::Motor::MySql | dbcontroler_motor::Motor::MariaDb).then(|| lote.tabla.esquema.clone()).flatten()
    });
    fila.append(&widgets::etiqueta(&format!("{} · {}", c.descripcion_en(base.as_deref()), lote.tabla.completo()), &["titulo-tarjeta"]));
    cuerpo.append(&fila);
    cuerpo.append(&widgets::parrafo(
        &{
            let c = q.cambios.borrow();
            let verbo = if c.filas() == 1 { "Se guardará" } else { "Se guardarán" };
            format!("{verbo} {} en una transacción: si una fila no cambia exactamente como se espera, no se guarda nada.", c.resumen())
        },
        &[],
    ));
    let codigo = gtk::TextView::new();
    codigo.set_editable(false);
    codigo.set_monospace(true);
    codigo.buffer().set_text(&vista);
    let s = gtk::ScrolledWindow::new();
    s.set_child(Some(&codigo));
    s.set_min_content_height(160);
    s.set_min_content_width(560);
    cuerpo.append(&s);
    let entrada = gtk::Entry::new();
    let escribir = produccion && borra;
    if produccion {
        cuerpo.append(&widgets::caja_mensaje("caja-error", "dialog-warning-symbolic", &format!("«{}» es una conexión de producción.", c.perfil.nombre)));
    }
    if escribir {
        cuerpo.append(&widgets::parrafo(&format!("Se van a borrar filas: escriba «{}» para confirmar.", lote.tabla.nombre), &["error-texto"]));
        cuerpo.append(&entrada);
    }
    let nombre = lote.tabla.nombre.clone();
    let (a, c2) = (app.clone(), c.clone());
    let lote = RefCell::new(Some(lote));
    widgets::dialogo(app.ventana.upcast_ref(), "Revisar los cambios", &cuerpo, &[("Cancelar", "cristal"), ("Guardar", if borra { "peligro" } else { "principal" })], move |r, _| {
        if r != Some(1) {
            return true;
        }
        if escribir && entrada.text().trim() != nombre {
            entrada.add_css_class("error");
            return false;
        }
        let Some(lote) = lote.borrow_mut().take() else { return true };
        c2.cerrar_esperas();
        let p = a.servicio.aplicar(c2.id, lote, true);
        let (a, c, f) = (a.clone(), c2.clone(), al_terminar.clone());
        glib::spawn_future_local(async move {
            match p.await {
                Ok(r) => {
                    let mut partes = Vec::new();
                    if r.actualizadas > 0 {
                        partes.push(formato::plural(r.actualizadas, "fila modificada", "filas modificadas"));
                    }
                    if r.insertadas > 0 {
                        partes.push(formato::plural(r.insertadas, "fila nueva", "filas nuevas"));
                    }
                    if r.borradas > 0 {
                        partes.push(formato::plural(r.borradas, "fila borrada", "filas borradas"));
                    }
                    a.avisos.mostrar(&format!("Guardado: {}", partes.join(", ")), TipoAviso::Ok);
                    f();
                }
                Err(e) => a.mostrar_error_motor("No se guardaron los cambios", &e, Some(&c)),
            }
        });
        true
    });
}

/// Si un resultado del editor sale de una sola tabla con clave, lo hace
/// editable y añade los botones de guardar y deshacer. `base`: la de la
/// pestaña en la que se ejecutó (la de la tabla si el origen no la dice).
pub fn preparar_edicion(app: Weak<App>, c: &Rc<ConexionUi>, q: &Rc<Cuadricula>, base: Option<String>) {
    let cols = q.columnas();
    let Some(origen) = cols.first().and_then(|x| x.origen.as_ref()).map(|o| o.tabla.clone()) else { return };
    if !cols.iter().all(|x| x.origen.as_ref().is_some_and(|o| o.tabla == origen)) {
        return;
    }
    let Some(a) = app.upgrade() else { return };
    let objeto = c.con_base(
        RefObjeto { base: origen.base.clone(), esquema: origen.esquema.clone(), nombre: origen.nombre.clone(), tipo: TipoObjeto::Tabla },
        base.as_deref(),
    );
    // La edición va a la tabla de esa base, con su nombre completo.
    let origen = objeto.ref_tabla();
    let p = a.servicio.detalle_tabla(c.id, objeto);
    let (q, c) = (q.clone(), c.clone());
    glib::spawn_future_local(async move {
        let Ok(d) = p.await else { return };
        let Some(clave) = d.clave_de_fila() else { return };
        let nombres: Vec<String> = q.columnas().iter().map(|x| x.origen.as_ref().map(|o| o.columna.clone()).unwrap_or_default()).collect();
        if !clave.iter().all(|k| nombres.contains(k)) || q.columnas().iter().zip(&nombres).any(|(x, n)| &x.nombre != n) {
            return;
        }
        q.poner_edicion(Some(Edicion { tabla: origen, clave }));
        let guardar = widgets::boton("Guardar cambios", Some("document-save-symbolic"), "principal");
        let deshacer = widgets::boton_icono("edit-undo-symbolic", "Deshacer los cambios");
        guardar.set_sensitive(false);
        deshacer.set_sensitive(false);
        q.barra.append(&deshacer);
        q.barra.append(&guardar);
        let (g2, d2, q2) = (guardar.clone(), deshacer.clone(), Rc::downgrade(&q));
        *q.al_editar.borrow_mut() = Some(Rc::new(move || {
            if let Some(q) = q2.upgrade() {
                let v = q.cambios.borrow().vacio();
                g2.set_sensitive(!v);
                d2.set_sensitive(!v);
            }
        }));
        let q2 = Rc::downgrade(&q);
        deshacer.connect_clicked(move |_| {
            if let Some(q) = q2.upgrade() {
                q.deshacer_cambios();
            }
        });
        let q2 = Rc::downgrade(&q);
        guardar.connect_clicked(move |_| {
            let (Some(q), Some(a)) = (q2.upgrade(), app.upgrade()) else { return };
            let q3 = Rc::downgrade(&q);
            guardar_cambios(&a, &c, &q, Rc::new(move || {
                if let Some(q) = q3.upgrade() {
                    q.deshacer_cambios();
                }
            }));
        });
    });
}

impl Pestana for PestanaTabla {
    fn raiz(&self) -> gtk::Widget {
        self.raiz.clone().upcast()
    }
    fn titulo(&self) -> String {
        // Con la base si no es la de la conexión: dos pestañas de tablas
        // homónimas de bases distintas no se confunden.
        if self.c.es_base_de_la_conexion(self.c.base_de(&self.objeto).as_deref()) {
            self.objeto.nombre.clone()
        } else {
            format!("{} · {}", self.objeto.nombre, self.c.base_de(&self.objeto).unwrap_or_default())
        }
    }
    fn icono(&self) -> &'static str {
        if self.objeto.tipo == TipoObjeto::Tabla { "view-grid-symbolic" } else { "view-reveal-symbolic" }
    }
    fn conexion(&self) -> Option<IdConexion> {
        Some(self.c.id)
    }
    fn base(&self) -> Option<String> {
        self.c.base_de(&self.objeto)
    }
    fn accion(&self, nombre: &str) -> bool {
        let Some(app) = self.app.upgrade() else { return false };
        let Some(t) = app.pestana_como::<PestanaTabla>(&self.raiz.clone().upcast()) else { return false };
        match nombre {
            "guardar" => t.guardar(),
            "refrescar" => t.cargar_datos(),
            _ => return false,
        }
        true
    }
    fn puede_cerrar(&self) -> bool {
        self.cuadricula.cambios.borrow().vacio()
    }
    fn al_cerrar(&self) {
        if let Some(c) = self.cupo.borrow_mut().take() {
            c.cerrar();
        }
    }
    fn como_any(&self) -> &dyn Any {
        self
    }
}

/// Nombre de un objeto para la cabecera: `esquema.nombre`, con la base
/// delante en SQL Server y cuando es de otra base que la de la conexión.
fn nombre_visible(c: &ConexionUi, o: &RefObjeto) -> String {
    let otra = !c.es_base_de_la_conexion(c.base_de(o).as_deref());
    match c.motor() {
        dbcontroler_motor::Motor::Sqlite => match &o.esquema {
            Some(e) if e != "main" => format!("{e}.{}", o.nombre),
            _ => o.nombre.clone(),
        },
        dbcontroler_motor::Motor::SqlServer => o.ref_tabla().completo(),
        dbcontroler_motor::Motor::Postgres if otra => o.ref_tabla().completo(),
        _ => o.ref_tabla().sin_base().completo(),
    }
}
