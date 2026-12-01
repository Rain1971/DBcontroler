//! Diseñador de tablas: rejilla de columnas (nombre, tipo, nulo, valor por
//! defecto, autoincremento, clave primaria, comentario) y «Revisar
//! cambios», que enseña el `ALTER TABLE` (o el `CREATE TABLE`) que genera
//! el asistente con sus avisos de pérdida de datos antes de aplicarlo.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

use dbcontroler_motor::Dialecto;
use dbcontroler_motor::fachada::IdConexion;
use dbcontroler_motor::introspeccion::{DetalleTabla, TipoRestriccion};
use dbcontroler_motor::sql::RefTabla;
use dbcontroler_motor::sql::ddl::{self, AccionReferencial, DefColumna, DefForanea, DefIndice, DefinicionTabla, TipoColumna};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::{App, ConexionUi, Pestana};
use crate::widgets::{self, TipoAviso};

fn accion(t: Option<&str>) -> AccionReferencial {
    match t.map(|x| x.to_ascii_uppercase().replace('_', " ")) {
        Some(x) if x.contains("CASCADE") => AccionReferencial::Cascada,
        Some(x) if x.contains("SET NULL") => AccionReferencial::PonerNulo,
        Some(x) if x.contains("SET DEFAULT") => AccionReferencial::PonerDefecto,
        Some(x) if x.contains("RESTRICT") => AccionReferencial::Restringir,
        _ => AccionReferencial::SinAccion,
    }
}

/// Definición del diseñador a partir de la introspección.
pub fn definicion_de(d: &DetalleTabla, dialecto: Dialecto) -> DefinicionTabla {
    let pk = d.clave_primaria.as_ref();
    DefinicionTabla {
        // Con la base: el ALTER, sp_rename y las propiedades extendidas de
        // SQL Server actúan en la base de la tabla.
        tabla: d.resumen.objeto.ref_tabla(),
        columnas: d
            .columnas
            .iter()
            .map(|c| DefColumna {
                nombre: c.nombre.clone(),
                tipo: TipoColumna::desde_servidor(dialecto, &c.tipo_servidor),
                nulable: c.nulable,
                defecto: c.defecto.clone(),
                autoincremento: c.autoincremento,
                comentario: c.comentario.clone(),
                generada: c.generada.clone(),
                intercalacion: c.intercalacion.clone(),
                nombre_original: Some(c.nombre.clone()),
            })
            .collect(),
        clave_primaria: pk.map(|p| p.columnas.clone()).unwrap_or_default(),
        nombre_clave_primaria: pk.and_then(|p| p.nombre.clone()),
        unicas: d.restricciones.iter().filter(|r| r.tipo == TipoRestriccion::Unica).map(|r| (r.nombre.clone(), r.columnas.clone())).collect(),
        comprobaciones: d
            .restricciones
            .iter()
            .filter(|r| r.tipo == TipoRestriccion::Comprobacion)
            .filter_map(|r| r.expresion.clone().map(|e| (r.nombre.clone(), e)))
            .collect(),
        foraneas: d
            .foraneas
            .iter()
            .map(|f| DefForanea {
                nombre: f.nombre.clone(),
                columnas: f.columnas.clone(),
                // Una clave foránea apunta siempre a su misma base.
                destino: f.destino.ref_tabla().sin_base(),
                columnas_destino: f.columnas_destino.clone(),
                al_borrar: accion(f.al_borrar.as_deref()),
                al_actualizar: accion(f.al_actualizar.as_deref()),
            })
            .collect(),
        indices: d
            .indices
            .iter()
            .filter(|i| !i.primario)
            .map(|i| DefIndice {
                nombre: i.nombre.clone(),
                columnas: i.columnas.iter().map(|c| (c.expresion.clone(), c.descendente)).collect(),
                unico: i.unico,
                metodo: i.metodo.clone(),
                condicion: i.condicion.clone(),
            })
            .collect(),
        comentario: d.resumen.comentario.clone(),
        opciones: Vec::new(),
    }
}

/// Tipos que se ofrecen en el menú de cada columna.
fn tipos_comunes() -> Vec<(&'static str, TipoColumna)> {
    vec![
        ("Entero", TipoColumna::Entero32),
        ("Entero grande", TipoColumna::Entero64),
        ("Decimal (10,2)", TipoColumna::Decimal { precision: 10, escala: 2 }),
        ("Real", TipoColumna::Real64),
        ("Texto (100)", TipoColumna::Texto { longitud: Some(100) }),
        ("Texto largo", TipoColumna::TextoLargo),
        ("Sí/no", TipoColumna::Booleano),
        ("Fecha", TipoColumna::Fecha),
        ("Fecha y hora", TipoColumna::FechaHora),
        ("Fecha y hora con zona", TipoColumna::FechaHoraZona),
        ("UUID", TipoColumna::Uuid),
        ("JSON", TipoColumna::Json),
        ("Binario", TipoColumna::Binario { longitud: None }),
    ]
}

struct FilaCol {
    nombre: gtk::Entry,
    tipo: gtk::Entry,
    original: Option<(String, TipoColumna)>,
    nulo: gtk::CheckButton,
    defecto: gtk::Entry,
    autoinc: gtk::CheckButton,
    pk: gtk::CheckButton,
    comentario: gtk::Entry,
    def: DefColumna,
    quitada: std::cell::Cell<bool>,
    widgets: Vec<gtk::Widget>,
}

struct Disenador {
    app: std::rc::Weak<App>,
    c: Rc<ConexionUi>,
    antes: Option<DefinicionTabla>,
    base: DefinicionTabla,
    nombre_tabla: gtk::Entry,
    rejilla: gtk::Grid,
    filas: RefCell<Vec<Rc<FilaCol>>>,
    al_aplicar: Rc<dyn Fn()>,
}

/// Diseñador. `antes`: la tabla tal como está (o `None` para crearla).
pub fn vista(app: &Rc<App>, c: &Rc<ConexionUi>, antes: Option<DefinicionTabla>, inicial: DefinicionTabla, al_aplicar: Rc<dyn Fn()>) -> gtk::Widget {
    let raiz = widgets::vbox(0);
    let barra = widgets::hbox(8);
    barra.add_css_class("barra-herramientas");
    barra.append(&widgets::etiqueta("Tabla", &["dim"]));
    let nombre_tabla = widgets::entrada(&inicial.tabla.nombre, "nombre_de_la_tabla");
    nombre_tabla.set_sensitive(antes.is_none());
    barra.append(&nombre_tabla);
    let anadir = widgets::boton("Añadir columna", Some("list-add-symbolic"), "cristal");
    barra.append(&anadir);
    barra.append(&widgets::relleno());
    let revisar = widgets::boton(if antes.is_some() { "Revisar cambios" } else { "Revisar y crear" }, Some("document-properties-symbolic"), "principal");
    barra.append(&revisar);
    raiz.append(&widgets::barra_desplazable(&barra));
    let rejilla = gtk::Grid::new();
    rejilla.set_column_spacing(8);
    rejilla.set_row_spacing(6);
    rejilla.set_margin_top(10);
    rejilla.set_margin_start(12);
    rejilla.set_margin_end(12);
    rejilla.add_css_class("rejilla-constructor");
    for (i, t) in ["Nombre", "Tipo", "", "Nulo", "Por defecto", "Autoinc.", "Clave", "Comentario", ""].iter().enumerate() {
        rejilla.attach(&widgets::etiqueta(t, &["etiqueta-seccion"]), i as i32, 0, 1, 1);
    }
    raiz.append(&widgets::desplazable(&rejilla));
    let nota = widgets::parrafo(
        "Las claves foráneas, índices y restricciones se conservan. Nada se aplica hasta que revise el script; los cambios que pierden datos se marcan en rojo.",
        &["tenue", "pequeno"],
    );
    nota.set_margin_start(12);
    nota.set_margin_bottom(10);
    raiz.append(&nota);
    let d = Rc::new(Disenador {
        app: Rc::downgrade(app),
        c: c.clone(),
        antes,
        base: inicial.clone(),
        nombre_tabla,
        rejilla,
        filas: RefCell::new(Vec::new()),
        al_aplicar,
    });
    for col in &inicial.columnas {
        d.anadir_fila(col.clone(), inicial.clave_primaria.contains(&col.nombre));
    }
    {
        let d2 = d.clone();
        anadir.connect_clicked(move |_| {
            let n = d2.filas.borrow().len() + 1;
            d2.anadir_fila(
                DefColumna {
                    nombre: format!("columna_{n}"),
                    tipo: TipoColumna::Texto { longitud: Some(100) },
                    nulable: true,
                    defecto: None,
                    autoincremento: false,
                    comentario: None,
                    generada: None,
                    intercalacion: None,
                    nombre_original: None,
                },
                false,
            );
        });
        let d2 = d.clone();
        revisar.connect_clicked(move |_| d2.revisar());
    }
    raiz.upcast()
}

impl Disenador {
    fn anadir_fila(self: &Rc<Self>, col: DefColumna, pk: bool) {
        let dialecto = self.c.dialecto();
        let fila = self.filas.borrow().len() as i32 + 1;
        let tipo_txt = col.tipo.sql(dialecto);
        let nombre = widgets::entrada(&col.nombre, "nombre");
        nombre.add_css_class("monoespacio");
        let tipo = widgets::entrada(&tipo_txt, "tipo");
        tipo.add_css_class("monoespacio");
        tipo.set_width_chars(16);
        let menu_tipos = {
            let t2 = tipo.clone();
            let lista = tipos_comunes()
                .into_iter()
                .map(|(n, t)| {
                    let t3 = t2.clone();
                    let sql = t.sql(dialecto);
                    (format!("{n}  ({sql})"), "", Rc::new(move || t3.set_text(&sql)) as Rc<dyn Fn()>)
                })
                .collect();
            widgets::boton_menu("pan-down-symbolic", None, "Tipos habituales", lista)
        };
        let nulo = gtk::CheckButton::new();
        nulo.set_active(col.nulable);
        let defecto = widgets::entrada(col.defecto.as_deref().unwrap_or(""), "");
        defecto.add_css_class("monoespacio");
        let autoinc = gtk::CheckButton::new();
        autoinc.set_active(col.autoincremento);
        let pkb = gtk::CheckButton::new();
        pkb.set_active(pk);
        let comentario = widgets::entrada(col.comentario.as_deref().unwrap_or(""), "");
        comentario.set_hexpand(true);
        let quitar = widgets::boton_icono("user-trash-symbolic", "Quitar la columna");
        let ws: Vec<gtk::Widget> = vec![
            nombre.clone().upcast(),
            tipo.clone().upcast(),
            menu_tipos.clone().upcast(),
            nulo.clone().upcast(),
            defecto.clone().upcast(),
            autoinc.clone().upcast(),
            pkb.clone().upcast(),
            comentario.clone().upcast(),
            quitar.clone().upcast(),
        ];
        for (i, w) in ws.iter().enumerate() {
            self.rejilla.attach(w, i as i32, fila, 1, 1);
        }
        let f = Rc::new(FilaCol {
            nombre,
            tipo,
            original: col.nombre_original.as_ref().map(|_| (tipo_txt.clone(), col.tipo.clone())),
            nulo,
            defecto,
            autoinc,
            pk: pkb,
            comentario,
            def: col,
            quitada: std::cell::Cell::new(false),
            widgets: ws,
        });
        let f2 = Rc::downgrade(&f);
        quitar.connect_clicked(move |_| {
            if let Some(f) = f2.upgrade() {
                let q = !f.quitada.get();
                f.quitada.set(q);
                for w in &f.widgets {
                    if q {
                        w.add_css_class("celda");
                        w.add_css_class("borrada");
                    } else {
                        w.remove_css_class("borrada");
                    }
                }
            }
        });
        self.filas.borrow_mut().push(f);
    }

    fn despues(&self) -> DefinicionTabla {
        let d = self.c.dialecto();
        let mut def = self.base.clone();
        def.tabla = RefTabla {
            base: self.base.tabla.base.clone(),
            esquema: self.base.tabla.esquema.clone(),
            nombre: self.nombre_tabla.text().trim().to_string(),
        };
        def.columnas.clear();
        def.clave_primaria.clear();
        for f in self.filas.borrow().iter().filter(|f| !f.quitada.get()) {
            let texto = f.tipo.text().trim().to_string();
            let tipo = match &f.original {
                Some((t, orig)) if *t == texto => orig.clone(),
                _ => match TipoColumna::desde_servidor(d, &texto) {
                    TipoColumna::Nativo(_) => TipoColumna::Nativo(texto.clone()),
                    t => t,
                },
            };
            let nombre = f.nombre.text().trim().to_string();
            let opc = |e: &gtk::Entry| {
                let t = e.text().trim().to_string();
                if t.is_empty() { None } else { Some(t) }
            };
            if f.pk.is_active() {
                def.clave_primaria.push(nombre.clone());
            }
            def.columnas.push(DefColumna {
                nombre,
                tipo,
                nulable: f.nulo.is_active(),
                defecto: opc(&f.defecto),
                autoincremento: f.autoinc.is_active(),
                comentario: opc(&f.comentario),
                ..f.def.clone()
            });
        }
        def
    }

    fn revisar(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let d = self.c.dialecto();
        let despues = self.despues();
        if despues.tabla.nombre.is_empty() {
            app.avisos.mostrar("Escriba el nombre de la tabla", TipoAviso::Info);
            return;
        }
        let r = match &self.antes {
            Some(a) => ddl::alterar_tabla(d, a, &despues),
            None => ddl::crear_tabla(d, &despues),
        };
        let script = match r {
            Ok(s) => s,
            Err(e) => {
                widgets::informar(app.ventana.upcast_ref(), "No se puede hacer este cambio", &e.to_string());
                return;
            }
        };
        if script.sentencias.is_empty() {
            app.avisos.mostrar("No hay cambios", TipoAviso::Info);
            return;
        }
        let cuerpo = widgets::vbox(10);
        if script.destructivo {
            cuerpo.append(&widgets::caja_mensaje("caja-error", "dialog-warning-symbolic", "Este cambio destruye datos (borra columnas o acorta tipos). Haga una copia antes si los necesita."));
        }
        for a in &script.avisos {
            cuerpo.append(&widgets::caja_mensaje("aviso-importante", "dialog-information-symbolic", a));
        }
        let texto = script.texto();
        let tv = gtk::TextView::new();
        tv.set_editable(false);
        tv.set_monospace(true);
        tv.buffer().set_text(&texto);
        let s = gtk::ScrolledWindow::new();
        s.set_child(Some(&tv));
        s.set_min_content_height(220);
        s.set_min_content_width(600);
        cuerpo.append(&s);
        let yo = self.clone();
        widgets::dialogo(
            app.ventana.upcast_ref(),
            if self.antes.is_some() { "Revisar el ALTER TABLE" } else { "Revisar el CREATE TABLE" },
            &cuerpo,
            &[("Cancelar", "cristal"), ("Copiar al editor", "cristal"), ("Aplicar", if script.destructivo { "peligro" } else { "principal" })],
            move |r, _| {
                let Some(app) = yo.app.upgrade() else { return true };
                match r {
                    Some(1) => {
                        crate::pantallas::editor::abrir_en(&app, Some(yo.c.clone()), yo.c.base_de_tabla(&yo.base.tabla), &texto);
                    }
                    Some(2) => {
                        let (yo, texto) = (yo.clone(), texto.clone());
                        glib::spawn_future_local(async move {
                            let Some(app) = yo.app.upgrade() else { return };
                            // En la base de la tabla (USE en SQL Server: el
                            // script ya la lleva, y así lo que no la lleva
                            // —expresiones, referencias— también va a ella).
                            let base = yo.c.base_de_tabla(&yo.base.tabla);
                            match crate::pantallas::ejecutar_interno(&app, &yo.c, &texto, true, Some(0), base).await {
                                Ok(r) if r.errores.is_empty() => {
                                    app.avisos.mostrar("Tabla actualizada", TipoAviso::Ok);
                                    app.cargar_catalogo(&yo.c);
                                    (yo.al_aplicar)();
                                }
                                Ok(r) => widgets::informar(app.ventana.upcast_ref(), "El cambio falló", &r.errores.join("\n")),
                                Err(e) => app.mostrar_error_motor("El cambio falló", &e, Some(&yo.c)),
                            }
                        });
                    }
                    _ => {}
                }
                true
            },
        );
    }
}

/// Pestaña de tabla nueva.
pub struct PestanaDisenador {
    raiz: gtk::Box,
    c: Rc<ConexionUi>,
    base: Option<String>,
}

impl Pestana for PestanaDisenador {
    fn raiz(&self) -> gtk::Widget {
        self.raiz.clone().upcast()
    }
    fn titulo(&self) -> String {
        "Tabla nueva".into()
    }
    fn icono(&self) -> &'static str {
        "list-add-symbolic"
    }
    fn conexion(&self) -> Option<IdConexion> {
        Some(self.c.id)
    }
    fn base(&self) -> Option<String> {
        self.base.clone()
    }
    fn como_any(&self) -> &dyn Any {
        self
    }
}

/// Abre el diseñador para crear una tabla en una base y un esquema (los de
/// la carpeta o el esquema del árbol desde el que se pide; `None` = los de
/// la conexión).
pub fn nueva_tabla(app: &Rc<App>, c: &Rc<ConexionUi>, base: Option<String>, esquema: Option<String>) {
    use dbcontroler_motor::Motor;
    let (base, esquema) = match c.motor() {
        // En SQLite la base adjunta es el esquema (main se omite).
        Motor::Sqlite => (None, esquema.filter(|e| e != "main")),
        // En MySQL y MariaDB la base es el esquema.
        Motor::MySql | Motor::MariaDb => (None, esquema.or(base)),
        Motor::SqlServer | Motor::Postgres => (base.or_else(|| c.base_trabajo()), esquema),
    };
    let def = DefinicionTabla {
        tabla: RefTabla { base: base.clone(), esquema, nombre: "tabla_nueva".into() },
        columnas: vec![DefColumna {
            nombre: "id".into(),
            tipo: TipoColumna::Entero64,
            nulable: false,
            defecto: None,
            autoincremento: true,
            comentario: None,
            generada: None,
            intercalacion: None,
            nombre_original: None,
        }],
        clave_primaria: vec!["id".into()],
        nombre_clave_primaria: None,
        unicas: vec![],
        comprobaciones: vec![],
        foraneas: vec![],
        indices: vec![],
        comentario: None,
        opciones: vec![],
    };
    let raiz = widgets::vbox(0);
    let a = Rc::downgrade(app);
    let c2 = c.clone();
    let def_base = def.tabla.clone();
    let w = vista(
        app,
        c,
        None,
        def,
        Rc::new(move || {
            if let Some(a) = a.upgrade()
                && let Some(n) = a.navegador.borrow().clone()
            {
                let _ = &c2;
                n.refrescar_perfiles();
            }
        }),
    );
    w.set_vexpand(true);
    raiz.append(&w);
    let base = c.base_de_tabla(&def_base);
    app.anadir_pestana(Rc::new(PestanaDisenador { raiz, c: c.clone(), base }));
}
