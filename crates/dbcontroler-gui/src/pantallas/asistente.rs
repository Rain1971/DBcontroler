//! Asistente guiado «¿Qué quieres consultar?».
//!
//! Lleva paso a paso hasta el SQL sin necesidad de saber SQL:
//!
//! 1. Elegir la tabla principal.
//! 2. Decir qué se quiere saber (ver filas, contar, sumar, la media…) y de
//!    qué campos; los campos de las tablas relacionadas por clave foránea
//!    también se ofrecen y la unión se añade sola.
//! 3. Las condiciones («país es ES», «total mayor que 100», «fecha este
//!    mes»…).
//! 4. Agrupar, ordenar y cuántas filas.
//!
//! Arriba hay una caja de texto libre: la frase se interpreta con
//! `asistente::interpretar` y rellena el formulario, que sigue siendo
//! editable. A la derecha se ve en todo momento la frase que se ha
//! entendido y el SQL generado, con «Ejecutar», «Abrir en el editor» y
//! «Abrir en el constructor».

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use dbcontroler_motor::ejecucion::{Cupo, EventoEjecucion, OrigenPeticion, Peticion};
use dbcontroler_motor::fachada::IdConexion;
use dbcontroler_motor::sql::asistente::{self, Accion, CampoGuiado, CondicionGuiada, PeticionGuiada};
use dbcontroler_motor::sql::constructor::{self, Operador};
use dbcontroler_motor::sql::{Catalogo, RefTabla};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::{App, ConexionUi, Pestana};
use crate::cuadricula::Cuadricula;
use crate::editor::EditorSql;
use crate::pantallas::constructor::OPERADORES;
use crate::widgets::{self, TipoAviso};

const ACCIONES: [(Accion, &str); 7] = [
    (Accion::Ver, "ver las filas"),
    (Accion::Contar, "contar"),
    (Accion::ContarDistintos, "contar los valores distintos de"),
    (Accion::Sumar, "sumar"),
    (Accion::Media, "la media de"),
    (Accion::Maximo, "el máximo de"),
    (Accion::Minimo, "el mínimo de"),
];

/// Nombre de una tabla para las listas (con el esquema solo si no es el
/// de por defecto).
fn nombre_tabla(cat: &Catalogo, t: &RefTabla) -> String {
    match &t.esquema {
        Some(e) if Some(e) != cat.esquema_por_defecto.as_ref() && e != "main" => format!("{} ({e})", t.nombre),
        _ => t.nombre.clone(),
    }
}

/// Texto de un campo visto desde la tabla principal.
pub fn nombre_campo(de: &RefTabla, c: &CampoGuiado) -> String {
    if &c.tabla == de { c.columna.clone() } else { format!("{} de {}", c.columna, c.tabla.nombre) }
}

/// Campos que se ofrecen para una tabla: los suyos, los de las tablas a las
/// que apunta y los de las tablas que apuntan a ella (un salto de clave
/// foránea en cada sentido).
pub fn campos_disponibles(cat: &Catalogo, de: &RefTabla) -> Vec<CampoGuiado> {
    let mut r: Vec<CampoGuiado> = Vec::new();
    let mut tablas: Vec<RefTabla> = vec![de.clone()];
    if let Some(t) = cat.tabla(de.esquema.as_deref(), &de.nombre) {
        for f in &t.foraneas {
            if !tablas.contains(&f.destino) {
                tablas.push(f.destino.clone());
            }
        }
    }
    for t in &cat.tablas {
        if t.foraneas.iter().any(|f| &f.destino == de) && !tablas.contains(&t.tabla) {
            tablas.push(t.tabla.clone());
        }
    }
    for rt in tablas {
        if let Some(t) = cat.tabla(rt.esquema.as_deref(), &rt.nombre) {
            for c in &t.columnas {
                r.push(CampoGuiado { tabla: t.tabla.clone(), columna: c.nombre.clone() });
            }
        }
    }
    r
}

/// Valores escritos en la caja de una condición, según el operador.
pub fn valores_de(op: Operador, texto: &str) -> Vec<String> {
    let t = texto.trim();
    match op {
        Operador::EsNulo | Operador::NoEsNulo => Vec::new(),
        Operador::En | Operador::NoEn => t.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
        Operador::Entre => match t.split_once(" y ").or_else(|| t.split_once(',')) {
            Some((a, b)) if !a.trim().is_empty() && !b.trim().is_empty() => vec![a.trim().to_string(), b.trim().to_string()],
            _ => Vec::new(),
        },
        _ if t.is_empty() => Vec::new(),
        _ => vec![t.to_string()],
    }
}

/// Texto de los valores de una condición (lo contrario de `valores_de`).
pub fn texto_valores(op: Operador, v: &[String]) -> String {
    match op {
        Operador::Entre => v.join(" y "),
        _ => v.join(", "),
    }
}

/// ¿Está completa la condición? Las que aún no tienen valor no se usan.
pub fn condicion_completa(c: &CondicionGuiada) -> bool {
    match c.operador {
        Operador::EsNulo | Operador::NoEsNulo => true,
        Operador::Entre => c.valores.len() == 2,
        _ => !c.valores.is_empty(),
    }
}

/// La petición sin las condiciones a medio escribir.
pub fn peticion_limpia(p: &PeticionGuiada) -> PeticionGuiada {
    let mut p = p.clone();
    p.donde.retain(condicion_completa);
    p
}

/// ¿Es numérico el tipo de una columna?
fn tipo_numerico(tipo: &str) -> bool {
    let x = tipo.to_ascii_lowercase();
    ["int", "dec", "num", "real", "float", "double", "money"].iter().any(|k| x.contains(k))
}

/// Lista desplegable con búsqueda.
fn desplegable_buscable(opciones: &[String], elegida: u32) -> gtk::DropDown {
    let v: Vec<&str> = opciones.iter().map(String::as_str).collect();
    let d = widgets::desplegable(&v, elegida);
    d.set_expression(Some(gtk::PropertyExpression::new(gtk::StringObject::static_type(), None::<gtk::Expression>, "string")));
    d.set_enable_search(opciones.len() > 12);
    d
}

pub struct PestanaAsistente {
    app: Weak<App>,
    raiz: gtk::Box,
    c: Rc<ConexionUi>,
    /// Base en la que trabaja (`None` = la de la conexión).
    base: Option<String>,
    peticion: RefCell<Option<PeticionGuiada>>,
    frase: gtk::Entry,
    entendido: gtk::Box,
    ejemplos: gtk::Box,
    formulario: gtk::Box,
    pasos: RefCell<Vec<gtk::Box>>,
    describe: gtk::Label,
    sql: Rc<EditorSql>,
    aviso: gtk::Label,
    botones: gtk::Box,
    pila: gtk::Stack,
    resultado: Rc<Cuadricula>,
    estado: gtk::Label,
    cambiando: Cell<bool>,
    pendiente: Cell<bool>,
    catalogo_visto: Cell<Option<usize>>,
}

/// Abre el asistente en una pestaña nueva (en la base de la conexión).
pub fn abrir(app: &Rc<App>, c: &Rc<ConexionUi>) -> Rc<PestanaAsistente> {
    abrir_en(app, c, None)
}

/// Abre el asistente en una base (`None` = la de la conexión): sus tablas
/// son las del catálogo de esa base y se ejecuta en ella.
pub fn abrir_en(app: &Rc<App>, c: &Rc<ConexionUi>, base: Option<String>) -> Rc<PestanaAsistente> {
    let base = base.filter(|_| c.motor() != dbcontroler_motor::Motor::Sqlite).or_else(|| c.base_trabajo());
    app.cargar_catalogo_de(c, base.as_deref());
    let p = PestanaAsistente::new(app, c, base);
    app.anadir_pestana(p.clone());
    p.construir_formulario();
    p.regenerar();
    p.esperar_catalogo();
    p
}

impl PestanaAsistente {
    fn new(app: &Rc<App>, c: &Rc<ConexionUi>, base: Option<String>) -> Rc<PestanaAsistente> {
        let raiz = widgets::vbox(0);

        // Cabecera con la frase libre.
        let arriba = widgets::vbox(10);
        arriba.set_margin_start(18);
        arriba.set_margin_end(18);
        arriba.set_margin_top(14);
        arriba.set_margin_bottom(8);
        let (cab, _, acciones) = widgets::cabecera(
            "¿Qué quieres consultar?",
            "Escríbalo con sus palabras o siga los pasos. No hace falta saber SQL: el asistente lo escribe por usted.",
        );
        cab.prepend(&widgets::insignia("help-faq-symbolic", true));
        let limpiar = widgets::boton("Empezar de nuevo", Some("edit-clear-all-symbolic"), "cristal");
        acciones.append(&limpiar);
        arriba.append(&cab);
        let fila_frase = widgets::hbox(8);
        let frase = widgets::entrada("", "Por ejemplo: cuántos pedidos por país del cliente este año, de mayor a menor");
        frase.add_css_class("frase-asistente");
        frase.set_hexpand(true);
        frase.set_primary_icon_name(Some("system-search-symbolic"));
        fila_frase.append(&frase);
        let entender = widgets::boton("Entender", Some("go-next-symbolic"), "principal");
        fila_frase.append(&entender);
        arriba.append(&fila_frase);
        let ejemplos = widgets::hbox(6);
        arriba.append(&ejemplos);
        let entendido = widgets::vbox(6);
        arriba.append(&entendido);
        raiz.append(&arriba);

        // Formulario por pasos (izquierda) y SQL (derecha).
        let formulario = widgets::vbox(12);
        formulario.set_margin_start(18);
        formulario.set_margin_end(10);
        formulario.set_margin_bottom(12);
        let lado = widgets::vbox(8);
        lado.set_margin_end(18);
        lado.set_margin_start(6);
        lado.set_margin_bottom(12);
        lado.set_size_request(340, -1);
        let tarjeta_sql = widgets::tarjeta(10);
        tarjeta_sql.append(&widgets::etiqueta("LO QUE HE ENTENDIDO", &["etiqueta-seccion"]));
        let describe = widgets::parrafo("Elija una tabla para empezar.", &["frase-guiada"]);
        tarjeta_sql.append(&describe);
        tarjeta_sql.append(&widgets::etiqueta("SQL GENERADO", &["etiqueta-seccion"]));
        let sql = EditorSql::new(c.dialecto());
        sql.vista.add_css_class("sql-vivo");
        sql.vista.set_editable(false);
        sql.poner_catalogo(c.catalogo_de(base.as_deref()));
        sql.raiz.set_vexpand(true);
        sql.raiz.set_size_request(-1, 160);
        tarjeta_sql.append(&sql.raiz);
        let aviso = widgets::etiqueta("", &["aviso-texto", "pequeno"]);
        aviso.set_wrap(true);
        aviso.set_visible(false);
        tarjeta_sql.append(&aviso);
        let botones = widgets::hbox(8);
        let ejecutar = widgets::boton("Ejecutar", Some("media-playback-start-symbolic"), "principal");
        let al_editor = widgets::boton("Editor", Some("document-edit-symbolic"), "cristal");
        al_editor.set_tooltip_text(Some("Abrir en el editor SQL"));
        let al_constructor = widgets::boton("Constructor", Some("applications-engineering-symbolic"), "cristal");
        al_constructor.set_tooltip_text(Some("Abrir en el constructor visual"));
        let copiar = widgets::boton_icono("edit-copy-symbolic", "Copiar el SQL");
        botones.append(&ejecutar);
        botones.append(&al_editor);
        botones.append(&al_constructor);
        botones.append(&widgets::relleno());
        botones.append(&copiar);
        tarjeta_sql.append(&botones);
        tarjeta_sql.set_vexpand(true);
        lado.append(&tarjeta_sql);

        let arriba_paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        arriba_paned.set_start_child(Some(&widgets::desplazable(&formulario)));
        arriba_paned.set_end_child(Some(&lado));
        arriba_paned.set_resize_end_child(false);
        arriba_paned.set_shrink_start_child(false);
        arriba_paned.set_shrink_end_child(false);

        // Resultado.
        let resultado = Cuadricula::new(c.dialecto());
        let pila = gtk::Stack::new();
        pila.add_named(
            &widgets::vacio(
                "media-playback-start-symbolic",
                "Sin resultados todavía",
                "Cuando el SQL esté listo, pulse «Ejecutar» (Ctrl+Intro) para ver aquí las filas.",
                None,
            ),
            Some("vacio"),
        );
        pila.add_named(&resultado.raiz, Some("datos"));
        let abajo = widgets::vbox(4);
        let estado = widgets::etiqueta("", &["dim", "pequeno"]);
        estado.set_halign(gtk::Align::Start);
        estado.set_margin_start(18);
        abajo.append(&estado);
        abajo.append(&pila);
        pila.set_vexpand(true);

        let paned = gtk::Paned::new(gtk::Orientation::Vertical);
        paned.set_start_child(Some(&arriba_paned));
        paned.set_end_child(Some(&abajo));
        paned.set_position(430);
        paned.set_vexpand(true);
        raiz.append(&paned);

        let p = Rc::new(PestanaAsistente {
            app: Rc::downgrade(app),
            raiz,
            c: c.clone(),
            base,
            peticion: RefCell::new(None),
            frase,
            entendido,
            ejemplos,
            formulario,
            pasos: RefCell::new(Vec::new()),
            describe,
            sql,
            aviso,
            botones,
            pila,
            resultado,
            estado,
            cambiando: Cell::new(false),
            pendiente: Cell::new(false),
            catalogo_visto: Cell::new(None),
        });

        let a = |f: fn(&Rc<PestanaAsistente>)| {
            let yo = Rc::downgrade(&p);
            move |_: &gtk::Button| {
                if let Some(p) = yo.upgrade() {
                    f(&p);
                }
            }
        };
        entender.connect_clicked(a(|p| p.interpretar_entrada()));
        limpiar.connect_clicked(a(|p| {
            *p.peticion.borrow_mut() = None;
            p.frase.set_text("");
            widgets::vaciar(&p.entendido);
            p.pila.set_visible_child_name("vacio");
            p.estado.set_text("");
            p.cambio(true);
        }));
        ejecutar.connect_clicked(a(|p| p.ejecutar()));
        al_editor.connect_clicked(a(|p| {
            if let Some(app) = p.app.upgrade() {
                crate::pantallas::editor::abrir_en(&app, Some(p.c.clone()), p.base.clone(), &p.sql.texto());
            }
        }));
        al_constructor.connect_clicked(a(|p| {
            if let Some(app) = p.app.upgrade() {
                // En la base del asistente: su SQL nombra las tablas sin la
                // base, y en la de la conexión serían otras o no existirían.
                crate::pantallas::constructor::abrir_en(&app, &p.c, p.base.clone(), Some(p.sql.texto()));
            }
        }));
        copiar.connect_clicked(a(|p| {
            widgets::copiar(&p.raiz, &p.sql.texto());
            if let Some(app) = p.app.upgrade() {
                app.avisos.mostrar("SQL copiado", TipoAviso::Ok);
            }
        }));
        let yo = Rc::downgrade(&p);
        p.frase.connect_activate(move |_| {
            if let Some(p) = yo.upgrade() {
                p.interpretar_entrada();
            }
        });
        p
    }

    fn catalogo(&self) -> Arc<Catalogo> {
        self.c.catalogo_de(self.base.as_deref())
    }

    /// Mientras el catálogo carga se enseña un estado vacío; cuando llega
    /// (o cambia) se reconstruye el formulario.
    fn esperar_catalogo(self: &Rc<Self>) {
        let yo = Rc::downgrade(self);
        let mut vueltas = 0u32;
        glib::timeout_add_local(Duration::from_millis(400), move || {
            let Some(p) = yo.upgrade() else { return glib::ControlFlow::Break };
            vueltas += 1;
            let n = p.catalogo().tablas.len();
            let terminado = (n > 0 && vueltas > 3) || vueltas > 150;
            if Some(n) != p.catalogo_visto.get() || terminado {
                p.catalogo_visto.set(Some(n));
                p.sql.poner_catalogo(p.catalogo());
                p.construir_formulario();
                p.regenerar();
            }
            if terminado { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
        });
    }

    /// Interpreta una frase (también se usa para las capturas).
    pub fn interpretar_frase(self: &Rc<Self>, frase: &str) {
        self.frase.set_text(frase);
        self.interpretar_entrada();
    }

    fn interpretar_entrada(self: &Rc<Self>) {
        let frase = self.frase.text().to_string();
        widgets::vaciar(&self.entendido);
        if frase.trim().is_empty() {
            return;
        }
        let cat = self.catalogo();
        if cat.tablas.is_empty() {
            self.entendido.append(&widgets::caja_mensaje(
                "caja-info",
                "content-loading-symbolic",
                "Todavía se están leyendo las tablas de la base. Inténtelo de nuevo en un momento.",
            ));
            return;
        }
        match asistente::interpretar(&cat, &frase) {
            Ok(i) => {
                let caja = widgets::hbox(12);
                caja.add_css_class("entendido");
                let icono = widgets::icono("object-select-symbolic", 20);
                icono.set_valign(gtk::Align::Start);
                caja.append(&icono);
                let textos = widgets::vbox(4);
                textos.set_hexpand(true);
                textos.append(&widgets::parrafo(&format!("Entendido: {}", i.entendido), &[]));
                if !i.ignorado.is_empty() {
                    let f = widgets::hbox(6);
                    f.append(&widgets::etiqueta("No he usado:", &["dim", "pequeno"]));
                    for x in &i.ignorado {
                        f.append(&widgets::etiqueta(x, &["ignorado", "pequeno"]));
                    }
                    textos.append(&f);
                }
                caja.append(&textos);
                let conf = widgets::vbox(2);
                conf.set_valign(gtk::Align::Center);
                let barra = gtk::LevelBar::for_interval(0.0, 100.0);
                barra.set_value(i.confianza as f64);
                barra.set_size_request(90, -1);
                conf.append(&barra);
                conf.append(&widgets::etiqueta(&format!("confianza {} %", i.confianza), &["dim", "pequeno"]));
                caja.append(&conf);
                self.entendido.append(&caja);
                *self.peticion.borrow_mut() = Some(i.peticion);
                self.cambio(true);
            }
            Err(e) => {
                self.entendido.append(&widgets::caja_mensaje(
                    "caja-error",
                    "dialog-question-symbolic",
                    &format!(
                        "No he entendido la frase ({e}). Nombre una tabla de la base, por ejemplo «ver {}», o siga los pasos de abajo.",
                        cat.tablas[0].tabla.nombre
                    ),
                ));
            }
        }
    }

    /// Frases de ejemplo hechas con las tablas de la conexión.
    fn poner_ejemplos(self: &Rc<Self>, cat: &Catalogo) {
        widgets::vaciar(&self.ejemplos);
        let mut frases: Vec<String> = Vec::new();
        // Una tabla con una sola clave foránea hacia otra con una columna
        // descriptiva da los mejores ejemplos («cuántos pedidos por país de
        // clientes»).
        const AGRUPABLES: [&str; 8] = ["pais", "país", "ciudad", "provincia", "categoria", "tipo", "estado", "genero"];
        let mut mejor: Option<(u8, String)> = None;
        for t in cat.tablas.iter().filter(|t| !t.foraneas.is_empty()) {
            for f in &t.foraneas {
                let Some(d) = cat.tabla(f.destino.esquema.as_deref(), &f.destino.nombre) else { continue };
                let candidata = d
                    .columnas
                    .iter()
                    .filter(|c| !c.en_clave_primaria && !c.nombre.ends_with("id") && !tipo_numerico(&c.tipo))
                    .map(|c| (if AGRUPABLES.contains(&c.nombre.to_lowercase().as_str()) { 2u8 } else { 0 }, c))
                    .max_by_key(|x| x.0);
                if let Some((nota, c)) = candidata {
                    let nota = nota + u8::from(t.foraneas.len() == 1);
                    if mejor.as_ref().is_none_or(|m| nota > m.0) {
                        mejor = Some((nota, format!("cuántos {} por {} de {}", t.tabla.nombre, c.nombre, d.tabla.nombre)));
                    }
                }
            }
        }
        if let Some((_, f)) = mejor {
            frases.push(f);
        }
        if let Some(t) = cat.tablas.first() {
            frases.push(format!("ver {} los 10 primeros", t.tabla.nombre));
            if let Some(c) = t.columnas.iter().find(|c| !c.en_clave_primaria && !c.nombre.ends_with("id") && tipo_numerico(&c.tipo)) {
                frases.push(format!("{} con {} mayor que 10", t.tabla.nombre, c.nombre));
            }
        }
        if frases.is_empty() {
            return;
        }
        self.ejemplos.append(&widgets::etiqueta("Pruebe:", &["dim", "pequeno"]));
        for f in frases.into_iter().take(3) {
            let b = gtk::Button::with_label(&f);
            b.add_css_class("plano");
            b.add_css_class("pequeno");
            let yo = Rc::downgrade(self);
            b.connect_clicked(move |_| {
                if let Some(p) = yo.upgrade() {
                    p.interpretar_frase(&f);
                }
            });
            self.ejemplos.append(&b);
        }
    }

    /// La petición ha cambiado: se regenera el SQL y, si hace falta, se
    /// vuelve a construir el formulario (en el siguiente ciclo, para no
    /// destruir el control que ha lanzado la señal).
    fn cambio(self: &Rc<Self>, formulario: bool) {
        if formulario {
            if self.pendiente.replace(true) {
                return;
            }
            let yo = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(p) = yo.upgrade() {
                    p.pendiente.set(false);
                    p.construir_formulario();
                    p.regenerar();
                }
            });
        } else {
            self.regenerar();
        }
    }

    /// Modifica la petición (si hay) y regenera.
    fn con_peticion(self: &Rc<Self>, formulario: bool, f: impl FnOnce(&mut PeticionGuiada)) {
        if self.cambiando.get() {
            return;
        }
        if let Some(p) = self.peticion.borrow_mut().as_mut() {
            f(p);
        }
        self.cambio(formulario);
    }

    /// Tarjeta de un paso: número en un círculo, título y explicación.
    fn paso(&self, n: u32, titulo: &str, explicacion: &str) -> gtk::Box {
        let t = widgets::tarjeta(10);
        let cab = widgets::hbox(10);
        cab.add_css_class("paso");
        let numero = gtk::Label::new(Some(&n.to_string()));
        numero.add_css_class("numero-paso");
        numero.set_valign(gtk::Align::Center);
        cab.append(&numero);
        let textos = widgets::vbox(0);
        textos.append(&widgets::etiqueta(titulo, &["titulo-tarjeta"]));
        if !explicacion.is_empty() {
            textos.append(&widgets::etiqueta(explicacion, &["dim", "pequeno"]));
        }
        cab.append(&textos);
        t.append(&cab);
        self.pasos.borrow_mut().push(cab);
        t
    }

    fn construir_formulario(self: &Rc<Self>) {
        self.cambiando.set(true);
        widgets::vaciar(&self.formulario);
        self.pasos.borrow_mut().clear();
        let cat = self.catalogo();
        self.poner_ejemplos(&cat);
        if cat.tablas.is_empty() {
            let cargando = self.catalogo_visto.get().is_none();
            self.formulario.append(&widgets::vacio(
                "view-grid-symbolic",
                if cargando { "Leyendo las tablas…" } else { "No hay tablas" },
                "El asistente necesita conocer las tablas de la base. En cuanto estén leídas podrá elegirlas aquí.",
                None,
            ));
            self.cambiando.set(false);
            return;
        }
        let pet = self.peticion.borrow().clone();

        // Paso 1: la tabla.
        let p1 = self.paso(1, "¿De qué tabla?", "La tabla principal de la consulta.");
        let mut nombres = vec!["Elija una tabla…".to_string()];
        nombres.extend(cat.tablas.iter().map(|t| nombre_tabla(&cat, &t.tabla)));
        let elegida = pet.as_ref().and_then(|p| cat.tablas.iter().position(|t| t.tabla == p.de)).map(|i| i as u32 + 1).unwrap_or(0);
        let d_tabla = desplegable_buscable(&nombres, elegida);
        d_tabla.set_halign(gtk::Align::Start);
        {
            let (yo, cat) = (Rc::downgrade(self), cat.clone());
            d_tabla.connect_selected_notify(move |d| {
                let Some(p) = yo.upgrade() else { return };
                if p.cambiando.get() {
                    return;
                }
                let i = d.selected() as usize;
                let nueva = if i == 0 {
                    None
                } else {
                    let de = cat.tablas[i - 1].tabla.clone();
                    let accion = p.peticion.borrow().as_ref().map(|x| x.accion).unwrap_or(Accion::Ver);
                    Some(PeticionGuiada { accion, de, campos: vec![], donde: vec![], agrupar_por: vec![], ordenar: None, limite: Some(100) })
                };
                *p.peticion.borrow_mut() = nueva;
                p.cambio(true);
            });
        }
        p1.append(&d_tabla);
        self.formulario.append(&p1);

        let Some(pet) = pet else {
            self.formulario.append(&widgets::caja_mensaje(
                "caja-info",
                "dialog-information-symbolic",
                "Elija la tabla principal y el asistente le irá mostrando los siguientes pasos. También puede escribir arriba lo que busca.",
            ));
            self.cambiando.set(false);
            return;
        };
        let campos = campos_disponibles(&cat, &pet.de);
        let nombres_campos: Vec<String> = campos.iter().map(|c| nombre_campo(&pet.de, c)).collect();
        let indice_campo = |c: &CampoGuiado| campos.iter().position(|x| x == c);

        // Paso 2: qué se quiere saber.
        let p2 = self.paso(2, "¿Qué quiere saber?", "Ver las filas o calcular un total, una media, un máximo…");
        let fila = widgets::hbox(8);
        fila.add_css_class("frase-guiada");
        fila.append(&widgets::etiqueta("Quiero", &[]));
        let acc: Vec<&str> = ACCIONES.iter().map(|a| a.1).collect();
        let d_acc = widgets::desplegable(&acc, ACCIONES.iter().position(|a| a.0 == pet.accion).unwrap_or(0) as u32);
        {
            let yo = Rc::downgrade(self);
            d_acc.connect_selected_notify(move |d| {
                let Some(p) = yo.upgrade() else { return };
                let a = ACCIONES[d.selected() as usize].0;
                p.con_peticion(true, |x| {
                    x.accion = a;
                    if a != Accion::Ver {
                        x.campos.truncate(1);
                    }
                    if a == Accion::Ver && matches!(x.ordenar, Some((None, _))) {
                        x.ordenar = None;
                    }
                });
            });
        }
        fila.append(&d_acc);
        p2.append(&fila);
        if pet.accion == Accion::Ver {
            p2.append(&widgets::etiqueta("Columnas que quiere ver (sin marcar ninguna, se ven todas):", &["dim", "pequeno"]));
            let flujo = gtk::FlowBox::new();
            flujo.set_selection_mode(gtk::SelectionMode::None);
            flujo.set_max_children_per_line(6);
            flujo.set_column_spacing(4);
            flujo.set_row_spacing(2);
            for (i, c) in campos.iter().enumerate() {
                let b = gtk::CheckButton::with_label(&nombres_campos[i]);
                b.set_active(pet.campos.contains(c));
                let (yo, c) = (Rc::downgrade(self), c.clone());
                b.connect_toggled(move |b| {
                    let Some(p) = yo.upgrade() else { return };
                    let activo = b.is_active();
                    let c = c.clone();
                    p.con_peticion(false, move |x| {
                        x.campos.retain(|y| y != &c);
                        if activo {
                            x.campos.push(c);
                        }
                    });
                });
                flujo.insert(&b, -1);
            }
            p2.append(&flujo);
        } else {
            let fila = widgets::hbox(8);
            fila.add_css_class("frase-guiada");
            let mut opciones: Vec<String> = Vec::new();
            let con_filas = pet.accion == Accion::Contar;
            if con_filas {
                opciones.push("todas las filas".into());
            }
            opciones.extend(nombres_campos.iter().cloned());
            let base = if con_filas { 1 } else { 0 };
            let elegido = pet.campos.first().and_then(indice_campo).map(|i| i + base).unwrap_or(0);
            let d = desplegable_buscable(&opciones, elegido as u32);
            if !con_filas && pet.campos.is_empty() {
                // Sin campo elegido se propone el primero numérico.
                let numerico = campos.iter().position(|c| {
                    cat.tabla(c.tabla.esquema.as_deref(), &c.tabla.nombre)
                        .and_then(|t| t.columna(&c.columna))
                        .is_some_and(|col| !col.en_clave_primaria && tipo_numerico(&col.tipo))
                });
                let i = numerico.unwrap_or(0);
                if let Some(c) = campos.get(i) {
                    d.set_selected(i as u32);
                    if let Some(x) = self.peticion.borrow_mut().as_mut() {
                        x.campos = vec![c.clone()];
                    }
                }
            }
            {
                let (yo, campos) = (Rc::downgrade(self), campos.clone());
                d.connect_selected_notify(move |d| {
                    let Some(p) = yo.upgrade() else { return };
                    let i = d.selected() as usize;
                    let campo = if i < base { None } else { campos.get(i - base).cloned() };
                    p.con_peticion(false, move |x| x.campos = campo.into_iter().collect());
                });
            }
            fila.append(&widgets::etiqueta(if con_filas { "Contar" } else { "del campo" }, &[]));
            fila.append(&d);
            p2.append(&fila);
        }
        self.formulario.append(&p2);

        // Paso 3: condiciones.
        let p3 = self.paso(3, "¿Con qué condiciones?", "Opcional. Se cumplen todas a la vez.");
        for (i, cond) in pet.donde.iter().enumerate() {
            p3.append(&self.fila_condicion(i, cond, &campos, &nombres_campos));
        }
        let nueva = widgets::boton("Añadir condición", Some("list-add-symbolic"), "cristal");
        nueva.set_halign(gtk::Align::Start);
        {
            let (yo, primero) = (Rc::downgrade(self), campos.first().cloned());
            nueva.connect_clicked(move |_| {
                let (Some(p), Some(c)) = (yo.upgrade(), primero.clone()) else { return };
                p.con_peticion(true, |x| x.donde.push(CondicionGuiada { campo: c, operador: Operador::Igual, valores: vec![] }));
            });
        }
        p3.append(&nueva);
        self.formulario.append(&p3);

        // Paso 4: agrupar, ordenar y cuántas filas.
        let p4 = self.paso(4, "¿Cómo lo presento?", "Agrupar, ordenar y cuántas filas enseñar.");
        let fila = widgets::hbox(8);
        fila.add_css_class("frase-guiada");
        fila.append(&widgets::etiqueta("Agrupado por", &[]));
        let mut og = vec!["nada".to_string()];
        og.extend(nombres_campos.iter().cloned());
        let gi = pet.agrupar_por.first().and_then(indice_campo).map(|i| i + 1).unwrap_or(0);
        let d_grupo = desplegable_buscable(&og, gi as u32);
        {
            let (yo, campos) = (Rc::downgrade(self), campos.clone());
            d_grupo.connect_selected_notify(move |d| {
                let Some(p) = yo.upgrade() else { return };
                let i = d.selected() as usize;
                let c = if i == 0 { None } else { campos.get(i - 1).cloned() };
                p.con_peticion(false, move |x| x.agrupar_por = c.into_iter().collect());
            });
        }
        fila.append(&d_grupo);
        p4.append(&fila);

        let fila = widgets::hbox(8);
        fila.add_css_class("frase-guiada");
        fila.append(&widgets::etiqueta("Ordenado por", &[]));
        let con_resultado = pet.accion != Accion::Ver;
        let mut oo = vec!["sin ordenar".to_string()];
        if con_resultado {
            oo.push("el resultado".into());
        }
        oo.extend(nombres_campos.iter().cloned());
        let desp = if con_resultado { 2 } else { 1 };
        let (oi, desc) = match &pet.ordenar {
            None => (0, false),
            Some((None, d)) => (if con_resultado { 1 } else { 0 }, *d),
            Some((Some(c), d)) => (indice_campo(c).map(|i| i + desp).unwrap_or(0), *d),
        };
        let d_orden = desplegable_buscable(&oo, oi as u32);
        let d_sentido = widgets::desplegable(&["de menor a mayor", "de mayor a menor"], desc as u32);
        d_sentido.set_sensitive(oi != 0);
        {
            let (yo, campos, ds) = (Rc::downgrade(self), campos.clone(), d_sentido.clone());
            d_orden.connect_selected_notify(move |d| {
                let Some(p) = yo.upgrade() else { return };
                let i = d.selected() as usize;
                ds.set_sensitive(i != 0);
                let desc = ds.selected() == 1;
                let o = match i {
                    0 => None,
                    1 if con_resultado => Some((None, desc)),
                    _ => campos.get(i - desp).cloned().map(|c| (Some(c), desc)),
                };
                p.con_peticion(false, move |x| x.ordenar = o);
            });
        }
        {
            let yo = Rc::downgrade(self);
            d_sentido.connect_selected_notify(move |d| {
                let Some(p) = yo.upgrade() else { return };
                let desc = d.selected() == 1;
                p.con_peticion(false, move |x| {
                    if let Some(o) = x.ordenar.as_mut() {
                        o.1 = desc;
                    }
                });
            });
        }
        fila.append(&d_orden);
        fila.append(&d_sentido);
        p4.append(&fila);

        let fila = widgets::hbox(8);
        fila.add_css_class("frase-guiada");
        fila.append(&widgets::etiqueta("Enseñar los", &[]));
        let limite = gtk::SpinButton::with_range(0.0, 1_000_000.0, 10.0);
        limite.set_value(pet.limite.unwrap_or(0) as f64);
        {
            let yo = Rc::downgrade(self);
            limite.connect_value_changed(move |s| {
                let Some(p) = yo.upgrade() else { return };
                let v = s.value() as u64;
                p.con_peticion(false, move |x| x.limite = if v == 0 { None } else { Some(v) });
            });
        }
        fila.append(&limite);
        fila.append(&widgets::etiqueta("primeros (0 = todos)", &["dim"]));
        p4.append(&fila);
        self.formulario.append(&p4);
        self.cambiando.set(false);
    }

    fn fila_condicion(self: &Rc<Self>, i: usize, cond: &CondicionGuiada, campos: &[CampoGuiado], nombres: &[String]) -> gtk::Box {
        let fila = widgets::hbox(6);
        fila.add_css_class("frase-guiada");
        fila.append(&widgets::etiqueta(if i == 0 { "donde" } else { "y" }, &["dim"]));
        let ci = campos.iter().position(|c| c == &cond.campo).unwrap_or(0);
        let d_campo = desplegable_buscable(nombres, ci as u32);
        let ops: Vec<&str> = OPERADORES.iter().map(|o| o.1).collect();
        let oi = OPERADORES.iter().position(|o| o.0 == cond.operador).unwrap_or(0);
        let d_op = widgets::desplegable(&ops, oi as u32);
        let valor = gtk::Entry::new();
        valor.set_hexpand(true);
        valor.set_width_chars(6);
        valor.set_text(&texto_valores(cond.operador, &cond.valores));
        let ayuda = |op: Operador| match op {
            Operador::Entre => "valor y valor",
            Operador::En | Operador::NoEn => "a, b, c",
            Operador::EsNulo | Operador::NoEsNulo => "",
            _ => "valor (también «hoy», «este mes», «últimos 7 días»…)",
        };
        valor.set_placeholder_text(Some(ayuda(cond.operador)));
        valor.set_sensitive(!matches!(cond.operador, Operador::EsNulo | Operador::NoEsNulo));
        {
            let (yo, campos) = (Rc::downgrade(self), campos.to_vec());
            d_campo.connect_selected_notify(move |d| {
                let Some(p) = yo.upgrade() else { return };
                let Some(c) = campos.get(d.selected() as usize).cloned() else { return };
                p.con_peticion(false, move |x| {
                    if let Some(k) = x.donde.get_mut(i) {
                        k.campo = c;
                    }
                });
            });
        }
        {
            let (yo, valor2) = (Rc::downgrade(self), valor.clone());
            d_op.connect_selected_notify(move |d| {
                let Some(p) = yo.upgrade() else { return };
                let op = OPERADORES[d.selected() as usize].0;
                valor2.set_sensitive(!matches!(op, Operador::EsNulo | Operador::NoEsNulo));
                valor2.set_placeholder_text(Some(ayuda(op)));
                let v = valores_de(op, &valor2.text());
                p.con_peticion(false, move |x| {
                    if let Some(k) = x.donde.get_mut(i) {
                        k.operador = op;
                        k.valores = v;
                    }
                });
            });
        }
        {
            let yo = Rc::downgrade(self);
            valor.connect_changed(move |e| {
                let Some(p) = yo.upgrade() else { return };
                let t = e.text().to_string();
                p.con_peticion(false, move |x| {
                    if let Some(k) = x.donde.get_mut(i) {
                        k.valores = valores_de(k.operador, &t);
                    }
                });
            });
        }
        let quitar = widgets::boton_icono("list-remove-symbolic", "Quitar la condición");
        {
            let yo = Rc::downgrade(self);
            quitar.connect_clicked(move |_| {
                if let Some(p) = yo.upgrade() {
                    p.con_peticion(true, |x| {
                        if i < x.donde.len() {
                            x.donde.remove(i);
                        }
                    });
                }
            });
        }
        fila.append(&d_campo);
        fila.append(&d_op);
        fila.append(&valor);
        fila.append(&quitar);
        fila
    }

    /// Genera el SQL de la petición y actualiza la frase, los pasos y los
    /// botones.
    fn regenerar(&self) {
        let pet = self.peticion.borrow().clone();
        let cat = self.catalogo();
        let marcar = |hechos: &[bool]| {
            let pasos = self.pasos.borrow();
            let mut actual_puesto = false;
            for (i, cab) in pasos.iter().enumerate() {
                cab.remove_css_class("hecho");
                cab.remove_css_class("actual");
                if hechos.get(i).copied().unwrap_or(false) {
                    cab.add_css_class("hecho");
                } else if !actual_puesto {
                    cab.add_css_class("actual");
                    actual_puesto = true;
                }
            }
        };
        self.aviso.set_visible(false);
        let Some(pet) = pet else {
            marcar(&[]);
            self.sql.poner_texto("");
            self.describe.set_text("Elija una tabla para empezar.");
            self.botones.set_sensitive(false);
            return;
        };
        let limpia = peticion_limpia(&pet);
        marcar(&[
            true,
            pet.accion == Accion::Ver || pet.accion == Accion::Contar || !pet.campos.is_empty(),
            !limpia.donde.is_empty(),
            !pet.agrupar_por.is_empty() || pet.ordenar.is_some() || pet.limite.is_some(),
        ]);
        self.describe.set_text(&asistente::describir(&limpia));
        let r = asistente::a_modelo(&cat, &limpia).and_then(|m| constructor::generar_sql(&m, self.c.dialecto()));
        match r {
            Ok(sql) => {
                self.sql.poner_texto(&sql);
                self.botones.set_sensitive(true);
                let incompletas = pet.donde.len() - limpia.donde.len();
                if incompletas > 0 {
                    self.aviso.set_text(&format!(
                        "{} sin valor todavía: no se usa hasta que la complete.",
                        crate::formato::plural(incompletas as u64, "condición", "condiciones")
                    ));
                    self.aviso.set_visible(true);
                }
            }
            Err(e) => {
                self.sql.poner_texto("");
                self.botones.set_sensitive(false);
                self.aviso.set_text(&format!("Aún no se puede escribir el SQL: {e}"));
                self.aviso.set_visible(true);
            }
        }
    }

    fn ejecutar(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let sql = self.sql.texto();
        if sql.trim().is_empty() {
            app.avisos.mostrar("Complete antes los pasos del asistente", TipoAviso::Info);
            return;
        }
        self.c.cerrar_esperas();
        let mut p = Peticion::new(sql);
        p.origen = OrigenPeticion::Constructor;
        p.base = self.base.clone();
        let ej = app.servicio.ejecutar(self.c.id, p, Cupo::con(app.prefs.borrow().limite_filas.max(100)));
        self.pila.set_visible_child_name("datos");
        self.estado.set_text("Ejecutando…");
        let yo = self.clone();
        glib::spawn_future_local(async move {
            let mut error = None;
            while let Ok(ev) = ej.eventos.recv().await {
                match ev {
                    EventoEjecucion::Columnas { columnas, .. } => yo.resultado.poner_columnas(columnas),
                    EventoEjecucion::Filas { filas, .. } => yo.resultado.anadir(filas),
                    EventoEjecucion::EsperandoCupo { .. } => ej.cupo.cerrar(),
                    EventoEjecucion::FinConjunto { completo, .. } => yo.resultado.terminar(!completo),
                    EventoEjecucion::FinSentencia(r) => {
                        if let Some(e) = r.error {
                            error = Some(e);
                        }
                    }
                    _ => {}
                }
            }
            let fin = ej.fin.await;
            match (fin, error) {
                (Ok(r), None) => {
                    let filas = crate::formato::plural(yo.resultado.len() as u64, "fila", "filas");
                    let tiempo = crate::formato::duracion(r.duracion);
                    yo.estado.set_text(&format!("{filas} en {tiempo}"));
                    if let Some(app) = yo.app.upgrade() {
                        app.estado.poner_resultado(&filas, &tiempo);
                    }
                }
                (_, Some(e)) => {
                    let t = dbcontroler_motor::sql::errores::traducir(yo.c.dialecto(), &e, Some(&yo.catalogo()));
                    yo.estado.set_text(&format!("{}: {}", t.titulo, e.mensaje));
                    yo.pila.set_visible_child_name("vacio");
                }
                (Err(e), None) => yo.estado.set_text(&e.to_string()),
            }
        });
    }
}

impl Pestana for PestanaAsistente {
    fn raiz(&self) -> gtk::Widget {
        self.raiz.clone().upcast()
    }
    fn titulo(&self) -> String {
        "¿Qué quieres consultar?".into()
    }
    fn icono(&self) -> &'static str {
        "help-faq-symbolic"
    }
    fn conexion(&self) -> Option<IdConexion> {
        Some(self.c.id)
    }
    fn base(&self) -> Option<String> {
        self.base.clone()
    }
    fn accion(&self, nombre: &str) -> bool {
        let Some(app) = self.app.upgrade() else { return false };
        let Some(p) = app.pestana_como::<PestanaAsistente>(&self.raiz.clone().upcast()) else { return false };
        match nombre {
            "ejecutar" | "ejecutar-script" => p.ejecutar(),
            _ => return false,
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
    fn valores_por_operador() {
        assert_eq!(valores_de(Operador::Igual, " ES "), vec!["ES".to_string()]);
        assert!(valores_de(Operador::Igual, "  ").is_empty());
        assert_eq!(valores_de(Operador::En, "ES, PT,,FR"), vec!["ES".to_string(), "PT".into(), "FR".into()]);
        assert_eq!(valores_de(Operador::Entre, "1 y 5"), vec!["1".to_string(), "5".into()]);
        assert!(valores_de(Operador::Entre, "1 y ").is_empty());
        assert!(valores_de(Operador::EsNulo, "x").is_empty());
        assert_eq!(texto_valores(Operador::Entre, &["1".into(), "5".into()]), "1 y 5");
    }

    #[test]
    fn campos_de_tablas_relacionadas() {
        let cat = crate::pruebas::tienda();
        let de = RefTabla::new(None, "pedidos");
        let campos = campos_disponibles(&cat, &de);
        // Los de pedidos, los de clientes (a la que apunta) y los de
        // lineas_pedido (que apunta a pedidos).
        assert!(campos.iter().any(|c| c.tabla.nombre == "pedidos" && c.columna == "total"));
        assert!(campos.iter().any(|c| c.tabla.nombre == "clientes" && c.columna == "pais"));
        assert!(campos.iter().any(|c| c.tabla.nombre == "lineas_pedido" && c.columna == "cantidad"));
        assert!(!campos.iter().any(|c| c.tabla.nombre == "productos"));
        let pais = campos.iter().find(|c| c.columna == "pais").expect("pais");
        assert_eq!(nombre_campo(&de, pais), "pais de clientes");
    }

    #[test]
    fn la_peticion_guiada_genera_sql() {
        let cat = crate::pruebas::tienda();
        let de = RefTabla::new(None, "pedidos");
        let pais = CampoGuiado { tabla: RefTabla::new(None, "clientes"), columna: "pais".into() };
        let p = PeticionGuiada {
            accion: Accion::Contar,
            de: de.clone(),
            campos: vec![],
            donde: vec![
                CondicionGuiada { campo: CampoGuiado { tabla: de.clone(), columna: "total".into() }, operador: Operador::Mayor, valores: vec!["100".into()] },
                // A medio escribir: no se usa.
                CondicionGuiada { campo: CampoGuiado { tabla: de, columna: "fecha".into() }, operador: Operador::Igual, valores: vec![] },
            ],
            agrupar_por: vec![pais],
            ordenar: Some((None, true)),
            limite: Some(10),
        };
        let limpia = peticion_limpia(&p);
        assert_eq!(limpia.donde.len(), 1);
        let m = asistente::a_modelo(&cat, &limpia).expect("modelo");
        let sql = constructor::generar_sql(&m, dbcontroler_motor::Dialecto::Sqlite).expect("sql");
        assert!(sql.contains("JOIN"), "{sql}");
        assert!(sql.contains("GROUP BY"), "{sql}");
        assert!(sql.contains("100"), "{sql}");
        assert!(sql.contains("LIMIT 10"), "{sql}");
    }
}
