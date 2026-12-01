//! Constructor visual de consultas: se arrastran tablas al lienzo (desde el
//! navegador o con «Añadir tabla»), las uniones por clave foránea se crean
//! solas (pulsando el símbolo de la línea se cambia el tipo), se marcan las
//! columnas, y abajo se ajustan alias, agregados, orden, filtros y límite.
//! El SQL se genera en vivo y es editable: si se cambia a mano y se puede
//! representar, el lienzo se actualiza; si no, un aviso explica por qué.
//!
//! Una caja puede ser una subconsulta: se crea vacía («Nueva subconsulta»)
//! o agrupando las cajas elegidas (Ctrl+clic en su título y «Agrupar en
//! subconsulta»). Fuera se ve como una tabla con sus columnas de salida y se
//! une con las demás; con doble clic (o su botón) se entra en ella y se
//! edita igual, con la ruta arriba para volver. Las subconsultas pueden
//! tener otras dentro. Cada columna muestra si está indexada (PK, UQ, IX,
//! ix si no es la primera del índice) y las uniones sin índice en ningún
//! lado se pintan discontinuas.

use std::any::Any;
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Duration;

use dbcontroler_motor::ejecucion::{Cupo, EventoEjecucion, OrigenPeticion, Peticion};
use dbcontroler_motor::fachada::IdConexion;
use dbcontroler_motor::resultado::normalizar;
use dbcontroler_motor::sql::constructor::{
    self, Agregado, AvisoIndice, ColumnaSalida, Condicion, Conector, ElementoFiltro, Expresion, IdNodo, IndiceCat, ModeloConsulta, Operador,
    Orden, RefColumna, TipoUnion, ValorFiltro,
};
use dbcontroler_motor::sql::lexico::{self, ClaseToken};
use dbcontroler_motor::sql::{Catalogo, RefTabla};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::{App, ConexionUi, Pestana};
use crate::cuadricula::Cuadricula;
use crate::dibujo;
use crate::editor::EditorSql;
use crate::estilo::Paleta;
use crate::widgets::{self, TipoAviso};

const AGREGADOS: [(Option<Agregado>, &str); 7] = [
    (None, "—"),
    (Some(Agregado::Contar), "Contar"),
    (Some(Agregado::ContarDistintos), "Contar distintos"),
    (Some(Agregado::Sumar), "Suma"),
    (Some(Agregado::Media), "Media"),
    (Some(Agregado::Minimo), "Mínimo"),
    (Some(Agregado::Maximo), "Máximo"),
];

pub const OPERADORES: [(Operador, &str); 15] = [
    (Operador::Igual, "es igual a"),
    (Operador::Distinto, "es distinto de"),
    (Operador::Mayor, "es mayor que"),
    (Operador::MayorIgual, "es al menos"),
    (Operador::Menor, "es menor que"),
    (Operador::MenorIgual, "es como mucho"),
    (Operador::Contiene, "contiene"),
    (Operador::EmpiezaPor, "empieza por"),
    (Operador::TerminaEn, "termina en"),
    (Operador::Como, "encaja con (LIKE)"),
    (Operador::En, "es uno de"),
    (Operador::NoEn, "no es ninguno de"),
    (Operador::Entre, "está entre"),
    (Operador::EsNulo, "está vacío"),
    (Operador::NoEsNulo, "no está vacío"),
];

const UNIONES: [(TipoUnion, &str, &str); 5] = [
    (TipoUnion::Interna, "⋈", "Solo las filas con pareja en las dos (INNER JOIN)"),
    (TipoUnion::Izquierda, "⟕", "Todas las de la izquierda (LEFT JOIN)"),
    (TipoUnion::Derecha, "⟖", "Todas las de la derecha (RIGHT JOIN)"),
    (TipoUnion::Completa, "⟗", "Todas las de las dos (FULL JOIN)"),
    (TipoUnion::Cruzada, "×", "Todas las combinaciones (CROSS JOIN)"),
];

/// Texto de un valor de filtro.
pub fn texto_valor(v: &ValorFiltro) -> String {
    match v {
        ValorFiltro::Ninguno => String::new(),
        ValorFiltro::Texto(t) | ValorFiltro::Numero(t) | ValorFiltro::Parametro(t) | ValorFiltro::Libre(t) => t.clone(),
        ValorFiltro::Booleano(b) => if *b { "sí" } else { "no" }.into(),
        ValorFiltro::Lista(l) => l.join(", "),
        ValorFiltro::Rango(a, b) => format!("{a} y {b}"),
        ValorFiltro::Columna(c) => c.columna.clone(),
    }
}

/// Valor de filtro a partir de lo escrito.
pub fn valor_de(op: Operador, t: &str) -> ValorFiltro {
    let t = t.trim();
    let uno = |x: &str| {
        let x = x.trim();
        let cero_delante = x.len() > 1 && x.starts_with('0') && !x.starts_with("0.") && !x.starts_with("0,");
        if !x.is_empty() && x.replace(',', ".").parse::<f64>().is_ok() && !cero_delante {
            ValorFiltro::Numero(x.replace(',', "."))
        } else {
            ValorFiltro::Texto(x.trim_matches('\'').to_string())
        }
    };
    match op {
        Operador::EsNulo | Operador::NoEsNulo => ValorFiltro::Ninguno,
        Operador::En | Operador::NoEn => ValorFiltro::Lista(t.split(',').map(|x| x.trim().trim_matches('\'').to_string()).filter(|x| !x.is_empty()).collect()),
        Operador::Entre => {
            let (a, b) = t.split_once(" y ").or_else(|| t.split_once(',')).unwrap_or((t, t));
            ValorFiltro::Rango(a.trim().to_string(), b.trim().to_string())
        }
        Operador::Contiene | Operador::EmpiezaPor | Operador::TerminaEn | Operador::Como => ValorFiltro::Texto(t.to_string()),
        _ => uno(t),
    }
}

/// Tabla a partir del texto arrastrado desde el navegador (con la base si
/// el nombre tiene tres partes: no se descarta).
pub fn tabla_arrastrada(d: dbcontroler_motor::Dialecto, texto: &str) -> Option<RefTabla> {
    let partes: Vec<String> = lexico::tokenizar_tolerante(d, texto)
        .into_iter()
        .filter(|t| matches!(t.clase, ClaseToken::Identificador | ClaseToken::IdentificadorCitado | ClaseToken::PalabraClave))
        .map(|t| t.valor)
        .collect();
    match partes.as_slice() {
        [n] => Some(RefTabla::new(None, n)),
        [e, n] => Some(RefTabla::new(Some(e), n)),
        [b, e, n] => Some(RefTabla::en_base(Some(b), Some(e), n)),
        _ => None,
    }
}

struct Tarjeta {
    caja: gtk::Box,
    columnas: Vec<(String, gtk::CheckButton)>,
    /// Marca de índice de cada columna (se rellena cuando llegan).
    marcas: Vec<(String, gtk::Label)>,
}

/// Índices de una tabla real, pedidos al servidor.
#[derive(Clone)]
enum EstadoIndices {
    Pidiendo,
    Listos(Vec<IndiceCat>),
    /// No se pudieron leer: no se marca nada ni se avisa.
    Fallo,
}

/// Texto corto de una subconsulta para su caja: tablas y lo que hace.
pub fn resumen_subconsulta(s: &ModeloConsulta) -> String {
    if s.tablas.is_empty() {
        return "vacía: entre para añadir tablas".into();
    }
    let mut partes = vec![s.tablas.iter().map(|n| if n.es_subconsulta() { format!("⧉{}", n.alias) } else { n.tabla.nombre.clone() }).collect::<Vec<_>>().join(" ⋈ ")];
    if s.columnas.iter().any(|c| c.agregado.is_some()) {
        partes.push("agrupada".into());
    }
    let filtros = s.filtro.elementos.len() + s.filtro_grupos.elementos.len();
    if filtros > 0 {
        partes.push(crate::formato::plural(filtros as u64, "filtro", "filtros"));
    }
    if s.distintas {
        partes.push("sin repetidas".into());
    }
    if let Some(l) = s.limite {
        partes.push(format!("{l} primeras"));
    }
    partes.join(" · ")
}

/// Marca corta y explicación de cómo está indexada una columna.
pub fn texto_marca(indices: &[IndiceCat], columna: &str) -> (String, String) {
    let m = constructor::marca_indice(indices, columna);
    let texto = if m.primario && m.encabeza {
        "PK"
    } else if m.unico {
        "UQ"
    } else if m.encabeza {
        "IX"
    } else if m.dentro || m.primario {
        "ix"
    } else {
        ""
    };
    let mut lineas: Vec<String> = indices
        .iter()
        .filter(|i| i.columnas.iter().any(|c| c.eq_ignore_ascii_case(columna)))
        .map(|i| {
            let tipo = if i.primario {
                "clave primaria"
            } else if i.unico {
                "único"
            } else {
                "índice"
            };
            let primera = i.columnas.first().is_some_and(|c| c.eq_ignore_ascii_case(columna));
            format!(
                "{} ({tipo}): {}{}",
                i.nombre,
                i.columnas.join(", "),
                if primera { "" } else { " — no es la primera columna: no sirve para buscar solo por esta" }
            )
        })
        .collect();
    if lineas.is_empty() {
        lineas.push("Sin índice: buscar o unir por esta columna recorre la tabla entera".into());
    }
    (texto.to_string(), lineas.join("\n"))
}

/// La misma ruta de subconsultas en un modelo nuevo, siguiendo los alias
/// (se corta donde un alias ya no está).
fn traducir_ruta(antes: &ModeloConsulta, ruta: &[IdNodo], nuevo: &ModeloConsulta) -> Vec<IdNodo> {
    let (mut a, mut n) = (antes, nuevo);
    let mut r = Vec::new();
    for id in ruta {
        let Some(alias) = a.nodo(*id).map(|x| x.alias.clone()) else { break };
        let Some(x) = n.tablas.iter().find(|x| x.es_subconsulta() && x.alias == alias) else { break };
        r.push(x.id);
        match (a.nodo(*id).and_then(|x| x.subconsulta.as_deref()), x.subconsulta.as_deref()) {
            (Some(sa), Some(sn)) => {
                a = sa;
                n = sn;
            }
            _ => break,
        }
    }
    r
}

/// Pasa las posiciones (también dentro de las subconsultas) de las cajas
/// que siguen estando al modelo nuevo.
fn conservar_posiciones(nuevo: &mut ModeloConsulta, antes: &ModeloConsulta) {
    let todas_en_cero = nuevo.tablas.iter().all(|n| n.x == 0.0 && n.y == 0.0);
    for (k, n) in nuevo.tablas.iter_mut().enumerate() {
        let previa = antes.tablas.iter().find(|a| a.alias == n.alias && a.es_subconsulta() == n.es_subconsulta() && (a.es_subconsulta() || a.tabla == n.tabla));
        if let Some(a) = previa {
            n.x = a.x;
            n.y = a.y;
            if let (Some(sn), Some(sa)) = (n.subconsulta.as_deref_mut(), a.subconsulta.as_deref()) {
                conservar_posiciones(sn, sa);
            }
        } else if todas_en_cero || (n.x == 0.0 && n.y == 0.0) {
            n.x = 40.0 + (k % 4) as f32 * 300.0;
            n.y = 30.0 + (k / 4) as f32 * 280.0 + if k % 2 == 1 { 40.0 } else { 0.0 };
        }
    }
}

pub struct PestanaConstructor {
    app: Weak<App>,
    raiz: gtk::Box,
    c: Rc<ConexionUi>,
    /// Base en la que trabaja (`None` = la de la conexión): sus tablas, su
    /// catálogo y donde se ejecuta.
    base: Option<String>,
    /// Modelo completo (el de la consulta principal).
    modelo: RefCell<ModeloConsulta>,
    /// Subconsulta que se está editando: ids de cajas desde la principal
    /// (`[]` = la principal).
    ruta: RefCell<Vec<IdNodo>>,
    migas: gtk::Box,
    /// Cajas elegidas (Ctrl+clic) para agrupar.
    seleccion: RefCell<Vec<IdNodo>>,
    agrupar: gtk::Button,
    indices: RefCell<HashMap<RefTabla, EstadoIndices>>,
    avisos_indices: RefCell<Vec<AvisoIndice>>,
    t_indices: Cell<bool>,
    fijo: gtk::Fixed,
    lineas: gtk::DrawingArea,
    tarjetas: RefCell<HashMap<IdNodo, Tarjeta>>,
    sql: Rc<EditorSql>,
    aviso: gtk::Label,
    cambiando: Cell<bool>,
    t_sql: RefCell<Option<glib::SourceId>>,
    rej_columnas: gtk::Box,
    rej_filtros: gtk::Box,
    limite: gtk::SpinButton,
    distintas: gtk::CheckButton,
    conector: gtk::DropDown,
    abajo: gtk::Notebook,
    resultado: Rc<Cuadricula>,
    estado: gtk::Label,
}

/// Abre el constructor (con un SELECT para empezar, si se da).
pub fn abrir(app: &Rc<App>, c: &Rc<ConexionUi>, sql: Option<String>) {
    abrir_en(app, c, None, sql);
}

/// Abre el constructor en una base (`None` = la de la conexión), con su
/// catálogo (que se pide antes si no se tiene).
pub fn abrir_en(app: &Rc<App>, c: &Rc<ConexionUi>, base: Option<String>, sql: Option<String>) {
    let base = base.filter(|_| c.motor() != dbcontroler_motor::Motor::Sqlite).or_else(|| c.base_trabajo());
    let (a, c2, b2) = (app.clone(), c.clone(), base.clone());
    app.con_catalogo_de(c, base.as_deref(), move |_| {
        abrir_con(&a, &c2, b2, sql);
    });
}

fn abrir_con(app: &Rc<App>, c: &Rc<ConexionUi>, base: Option<String>, sql: Option<String>) -> Rc<PestanaConstructor> {
    let p = PestanaConstructor::new(app, c, base);
    app.anadir_pestana(p.clone());
    match sql {
        Some(s) => {
            // Sin pasar por el aviso de «SQL cambiado a mano».
            p.cambiando.set(true);
            p.sql.poner_texto(&s);
            p.cambiando.set(false);
            p.desde_sql(true);
        }
        None => p.reconstruir(true),
    }
    p
}

/// Abre el constructor con un SELECT y luego hace algo con él (capturas).
pub(crate) fn abrir_y(app: &Rc<App>, c: &Rc<ConexionUi>, sql: String, despues: impl FnOnce(&Rc<PestanaConstructor>) + 'static) {
    let base = c.base_trabajo();
    let (a, c2, b2) = (app.clone(), c.clone(), base.clone());
    app.con_catalogo_de(c, base.as_deref(), move |_| {
        let p = abrir_con(&a, &c2, b2, Some(sql));
        despues(&p);
    });
}

impl PestanaConstructor {
    /// Suelta una columna sobre otra como lo haría el ratón, emitiendo la
    /// señal «drop» del destino de la fila (capturas y pruebas).
    pub(crate) fn soltar_columna(self: &Rc<Self>, origen: (IdNodo, &str), destino: (IdNodo, &str)) -> bool {
        let fila = {
            let t = self.tarjetas.borrow();
            t.get(&destino.0).and_then(|t| t.columnas.iter().find(|(c, _)| c == destino.1)).and_then(|(_, cb)| cb.parent())
        };
        let Some(fila) = fila else { return false };
        let controles = fila.observe_controllers();
        let destino_drop = (0..controles.n_items()).filter_map(|i| controles.item(i)).find_map(|o| o.downcast::<gtk::DropTarget>().ok());
        let Some(d) = destino_drop else { return false };
        let valor = glib::Bytes::from(format!("{}\t{}", origen.0, origen.1).as_bytes()).to_value();
        d.emit_by_name::<bool>("drop", &[&glib::BoxedValue(valor), &0f64, &0f64])
    }

    /// Abre el menú de la primera unión (capturas).
    pub(crate) fn menu_primera_union(self: &Rc<Self>) {
        let punto = {
            let m = self.actual();
            let t = self.tarjetas.borrow();
            m.uniones.first().and_then(|u| {
                let (a, b) = (t.get(&u.izquierda)?, t.get(&u.derecha)?);
                self.extremos(a, b, u.parejas.first())
            })
        };
        if let Some((x1, y1, x2, y2)) = punto {
            self.clic_lienzo((x1 + x2) / 2.0, (y1 + y2) / 2.0);
        }
    }

    /// Ids de las cajas del nivel actual (capturas).
    pub(crate) fn ids_cajas(&self) -> Vec<IdNodo> {
        self.actual().tablas.iter().map(|n| n.id).collect()
    }
}

impl PestanaConstructor {
    fn new(app: &Rc<App>, c: &Rc<ConexionUi>, base: Option<String>) -> Rc<PestanaConstructor> {
        let raiz = widgets::vbox(0);
        let barra = widgets::hbox(6);
        barra.add_css_class("barra-herramientas");
        let anadir = gtk::MenuButton::new();
        anadir.add_css_class("icono");
        let ca = widgets::hbox(6);
        ca.append(&widgets::icono("list-add-symbolic", 16));
        ca.append(&gtk::Label::new(Some("Añadir tabla")));
        anadir.set_child(Some(&ca));
        barra.append(&anadir);
        let nueva_sub = widgets::boton("Nueva subconsulta", Some("view-dual-symbolic"), "cristal");
        nueva_sub.set_tooltip_text(Some("Añade una caja vacía que es un SELECT propio: entre en ella para añadirle tablas"));
        barra.append(&nueva_sub);
        let agrupar = widgets::boton("Agrupar en subconsulta", Some("object-group-symbolic"), "cristal");
        agrupar.set_tooltip_text(Some("Mete las cajas elegidas (Ctrl+clic en su título) en una subconsulta"));
        agrupar.set_sensitive(false);
        barra.append(&agrupar);
        let limpiar = widgets::boton_icono("edit-clear-all-symbolic", "Empezar de nuevo");
        barra.append(&limpiar);
        let estado = widgets::etiqueta("Arrastre tablas desde el navegador o use «Añadir tabla».", &["dim", "pequeno"]);
        estado.set_hexpand(true);
        estado.set_ellipsize(gtk::pango::EllipsizeMode::End);
        barra.append(&estado);
        let ejecutar = widgets::boton("Ejecutar", Some("media-playback-start-symbolic"), "principal");
        let al_editor = widgets::boton("Abrir en el editor", Some("document-edit-symbolic"), "cristal");
        barra.append(&ejecutar);
        barra.append(&al_editor);
        raiz.append(&widgets::barra_desplazable(&barra));

        // Lienzo.
        let lineas = gtk::DrawingArea::new();
        lineas.set_content_width(2400);
        lineas.set_content_height(1400);
        let fijo = gtk::Fixed::new();
        fijo.set_size_request(2400, 1400);
        let capa = gtk::Overlay::new();
        capa.set_child(Some(&lineas));
        capa.add_overlay(&fijo);
        let lienzo = gtk::ScrolledWindow::new();
        lienzo.set_child(Some(&capa));
        lienzo.add_css_class("lienzo");
        lienzo.set_vexpand(true);
        // Ruta de subconsultas («Consulta principal › sub1 › …»).
        let migas = widgets::hbox(4);
        migas.add_css_class("migas-constructor");
        let arriba = widgets::vbox(4);
        arriba.append(&migas);
        arriba.append(&lienzo);
        arriba.set_margin_start(8);
        arriba.set_margin_end(8);
        arriba.set_margin_top(6);

        // Parte de abajo: rejillas y SQL.
        let abajo = gtk::Notebook::new();
        abajo.set_show_border(false);
        let rej_columnas = widgets::vbox(4);
        rej_columnas.add_css_class("rejilla-constructor");
        abajo.append_page(&widgets::desplazable(&rej_columnas), Some(&gtk::Label::new(Some("Columnas"))));
        let filtros = widgets::vbox(6);
        filtros.add_css_class("rejilla-constructor");
        let cab_filtros = widgets::hbox(8);
        cab_filtros.append(&widgets::etiqueta("Se cumplen", &["dim"]));
        let conector = widgets::desplegable(&["todas las condiciones (Y)", "alguna condición (O)"], 0);
        cab_filtros.append(&conector);
        cab_filtros.append(&widgets::relleno());
        let nuevo_filtro = widgets::boton("Añadir filtro", Some("list-add-symbolic"), "cristal");
        cab_filtros.append(&nuevo_filtro);
        filtros.append(&cab_filtros);
        let rej_filtros = widgets::vbox(4);
        filtros.append(&rej_filtros);
        abajo.append_page(&widgets::desplazable(&filtros), Some(&gtk::Label::new(Some("Filtros"))));
        let opciones = widgets::vbox(10);
        opciones.add_css_class("rejilla-constructor");
        let distintas = gtk::CheckButton::with_label("Quitar filas repetidas (DISTINCT)");
        opciones.append(&distintas);
        let limite = gtk::SpinButton::with_range(0.0, 1_000_000.0, 10.0);
        opciones.append(&widgets::fila_ajuste("Límite de filas", "0 = sin límite", &limite));
        abajo.append_page(&opciones, Some(&gtk::Label::new(Some("Opciones"))));
        let resultado = Cuadricula::new(c.dialecto());
        abajo.append_page(&resultado.raiz, Some(&gtk::Label::new(Some("Resultado"))));
        let sql = EditorSql::new(c.dialecto());
        sql.vista.add_css_class("sql-vivo");
        sql.poner_catalogo(c.catalogo_de(base.as_deref()));
        let aviso = widgets::etiqueta("", &["aviso-texto", "pequeno"]);
        aviso.set_wrap(true);
        let lado_sql = widgets::vbox(4);
        lado_sql.append(&widgets::etiqueta("SQL GENERADO (EDITABLE)", &["etiqueta-seccion"]));
        lado_sql.append(&sql.raiz);
        lado_sql.append(&aviso);
        lado_sql.set_size_request(420, -1);
        lado_sql.set_margin_end(8);
        let fila_abajo = gtk::Paned::new(gtk::Orientation::Horizontal);
        fila_abajo.set_start_child(Some(&abajo));
        fila_abajo.set_end_child(Some(&lado_sql));
        fila_abajo.set_resize_end_child(false);
        let paned = gtk::Paned::new(gtk::Orientation::Vertical);
        paned.set_start_child(Some(&arriba));
        paned.set_end_child(Some(&fila_abajo));
        paned.set_position(360);
        paned.set_vexpand(true);
        raiz.append(&paned);

        let p = Rc::new(PestanaConstructor {
            app: Rc::downgrade(app),
            raiz,
            c: c.clone(),
            base,
            modelo: RefCell::new(ModeloConsulta { agrupacion_automatica: true, ..ModeloConsulta::default() }),
            ruta: RefCell::new(Vec::new()),
            migas,
            seleccion: RefCell::new(Vec::new()),
            agrupar,
            indices: RefCell::new(HashMap::new()),
            avisos_indices: RefCell::new(Vec::new()),
            t_indices: Cell::new(false),
            fijo,
            lineas,
            tarjetas: RefCell::new(HashMap::new()),
            sql,
            aviso,
            cambiando: Cell::new(false),
            t_sql: RefCell::new(None),
            rej_columnas,
            rej_filtros,
            limite,
            distintas,
            conector,
            abajo,
            resultado,
            estado,
        });
        anadir.set_popover(Some(&p.selector_tablas()));
        let yo = Rc::downgrade(&p);
        p.lineas.set_draw_func(move |a, cr, _, _| {
            if let Some(p) = yo.upgrade() {
                p.dibujar_lineas(cr, &Paleta::de(a));
            }
        });
        // Soltar tablas desde el navegador.
        let soltar = gtk::DropTarget::new(glib::types::Type::STRING, gtk::gdk::DragAction::COPY);
        let yo = Rc::downgrade(&p);
        soltar.connect_drop(move |_, v, x, y| {
            let Some(p) = yo.upgrade() else { return false };
            let Ok(t) = v.get::<String>() else { return false };
            match tabla_arrastrada(p.c.dialecto(), &t) {
                Some(r) => {
                    p.anadir_tabla(r, x as f32, y as f32);
                    true
                }
                None => false,
            }
        });
        p.fijo.add_controller(soltar);
        // Clic en el símbolo de una unión.
        let clic = gtk::GestureClick::new();
        let yo = Rc::downgrade(&p);
        clic.connect_pressed(move |_, _, x, y| {
            if let Some(p) = yo.upgrade() {
                p.clic_lienzo(x, y);
            }
        });
        p.fijo.add_controller(clic);
        // SQL editado a mano.
        let yo = Rc::downgrade(&p);
        *p.sql.al_cambiar.borrow_mut() = Some(Rc::new(move || {
            let Some(p) = yo.upgrade() else { return };
            if p.cambiando.get() {
                return;
            }
            if let Some(id) = p.t_sql.borrow_mut().take() {
                id.remove();
            }
            let yo2 = Rc::downgrade(&p);
            let id = glib::timeout_add_local_once(Duration::from_millis(600), move || {
                if let Some(p) = yo2.upgrade() {
                    p.t_sql.borrow_mut().take();
                    p.desde_sql(false);
                }
            });
            *p.t_sql.borrow_mut() = Some(id);
        }));
        {
            let a = |f: fn(&Rc<PestanaConstructor>)| {
                let yo = Rc::downgrade(&p);
                move |_: &gtk::Button| {
                    if let Some(p) = yo.upgrade() {
                        f(&p);
                    }
                }
            };
            limpiar.connect_clicked(a(|p| {
                *p.modelo.borrow_mut() = ModeloConsulta { agrupacion_automatica: true, ..ModeloConsulta::default() };
                p.ruta.borrow_mut().clear();
                p.seleccion.borrow_mut().clear();
                p.reconstruir(true);
            }));
            nueva_sub.connect_clicked(a(|p| p.nueva_subconsulta()));
            p.agrupar.connect_clicked(a(|p| p.agrupar_seleccion()));
            ejecutar.connect_clicked(a(|p| p.ejecutar()));
            al_editor.connect_clicked(a(|p| {
                if let Some(app) = p.app.upgrade() {
                    crate::pantallas::editor::abrir_en(&app, Some(p.c.clone()), p.base.clone(), &p.sql.texto());
                }
            }));
            nuevo_filtro.connect_clicked(a(|p| p.nuevo_filtro()));
            let yo = Rc::downgrade(&p);
            p.distintas.connect_toggled(move |b| {
                if let Some(p) = yo.upgrade()
                    && !p.cambiando.get()
                {
                    p.actual_mut().distintas = b.is_active();
                    p.generar();
                }
            });
            let yo = Rc::downgrade(&p);
            p.limite.connect_value_changed(move |s| {
                if let Some(p) = yo.upgrade()
                    && !p.cambiando.get()
                {
                    let v = s.value() as u64;
                    p.actual_mut().limite = if v == 0 { None } else { Some(v) };
                    p.generar();
                }
            });
            let yo = Rc::downgrade(&p);
            p.conector.connect_selected_notify(move |d| {
                if let Some(p) = yo.upgrade()
                    && !p.cambiando.get()
                {
                    p.actual_mut().filtro.conector = if d.selected() == 1 { Conector::O } else { Conector::Y };
                    p.generar();
                }
            });
        }
        p
    }

    fn catalogo(&self) -> std::sync::Arc<Catalogo> {
        self.c.catalogo_de(self.base.as_deref())
    }

    /// Deja la ruta en el nivel más hondo que siga existiendo.
    fn validar_ruta(&self) {
        let m = self.modelo.borrow();
        let mut r = self.ruta.borrow_mut();
        while m.en_ruta(&r).is_none() {
            r.pop();
        }
    }

    /// Modelo del nivel que se está editando.
    fn actual(&self) -> Ref<'_, ModeloConsulta> {
        let ruta = self.ruta.borrow().clone();
        Ref::map(self.modelo.borrow(), |m| m.en_ruta(&ruta).unwrap_or(m))
    }

    /// Como [`PestanaConstructor::actual`], para cambiarlo.
    fn actual_mut(&self) -> RefMut<'_, ModeloConsulta> {
        let ruta = self.ruta.borrow().clone();
        RefMut::map(self.modelo.borrow_mut(), |m| if m.en_ruta(&ruta).is_some() { m.en_ruta_mut(&ruta).expect("ruta válida") } else { m })
    }

    /// Entra en el nivel de la ruta dada (`[]` = la consulta principal).
    fn ir_a(self: &Rc<Self>, ruta: Vec<IdNodo>) {
        *self.ruta.borrow_mut() = ruta;
        self.validar_ruta();
        self.seleccion.borrow_mut().clear();
        self.reconstruir(false);
        let dentro = !self.ruta.borrow().is_empty();
        self.estado.set_text(if dentro {
            "Dentro de la subconsulta: marque las columnas que debe sacar; fuera se verán como columnas de su caja."
        } else {
            "Consulta principal."
        });
    }

    /// Entra en una subconsulta del nivel actual.
    pub(crate) fn entrar(self: &Rc<Self>, id: IdNodo) {
        let mut r = self.ruta.borrow().clone();
        r.push(id);
        self.ir_a(r);
    }

    /// Pinta la ruta de subconsultas.
    fn rellenar_migas(self: &Rc<Self>) {
        widgets::vaciar(&self.migas);
        let ruta = self.ruta.borrow().clone();
        if ruta.is_empty() {
            self.migas.append(&widgets::etiqueta("Consulta principal", &["miga-actual"]));
        } else {
            let principal = gtk::Button::with_label("Consulta principal");
            principal.add_css_class("plano");
            let yo = Rc::downgrade(self);
            principal.connect_clicked(move |_| {
                if let Some(p) = yo.upgrade() {
                    p.ir_a(Vec::new());
                }
            });
            self.migas.append(&principal);
        }
        let m = self.modelo.borrow();
        let mut nivel: &ModeloConsulta = &m;
        for (k, id) in ruta.iter().enumerate() {
            let Some(n) = nivel.nodo(*id) else { break };
            self.migas.append(&widgets::etiqueta("›", &["dim"]));
            if k + 1 == ruta.len() {
                self.migas.append(&widgets::etiqueta(&format!("⧉ {}", n.alias), &["miga-actual"]));
            } else {
                let b = gtk::Button::with_label(&format!("⧉ {}", n.alias));
                b.add_css_class("plano");
                let (yo, hasta) = (Rc::downgrade(self), ruta[..=k].to_vec());
                b.connect_clicked(move |_| {
                    if let Some(p) = yo.upgrade() {
                        p.ir_a(hasta.clone());
                    }
                });
                self.migas.append(&b);
            }
            match n.subconsulta.as_deref() {
                Some(s) => nivel = s,
                None => break,
            }
        }
        let ayuda = widgets::etiqueta(
            if ruta.is_empty() {
                "Arrastre una columna sobre otra para unirlas y pulse el símbolo de la línea para LEFT JOIN · Ctrl+clic en títulos para agrupar"
            } else {
                "Editando una subconsulta: lo de abajo (columnas, filtros, opciones) es de este nivel."
            },
            &["dim", "pequeno"],
        );
        ayuda.set_hexpand(true);
        ayuda.set_xalign(1.0);
        ayuda.set_ellipsize(gtk::pango::EllipsizeMode::End);
        self.migas.append(&ayuda);
    }

    fn nueva_subconsulta(self: &Rc<Self>) {
        let id = {
            let mut m = self.actual_mut();
            let n = m.tablas.len() as f32;
            constructor::nueva_subconsulta(&mut m, 40.0 + (n % 4.0) * 300.0, 30.0 + (n / 4.0).floor() * 260.0)
        };
        self.reconstruir(true);
        self.entrar(id);
    }

    pub(crate) fn agrupar_seleccion(self: &Rc<Self>) {
        let ids = self.seleccion.borrow().clone();
        let cat = self.catalogo();
        let r = constructor::agrupar_en_subconsulta(&mut self.actual_mut(), &cat, &ids);
        match r {
            Ok(a) => {
                self.seleccion.borrow_mut().clear();
                self.reconstruir(true);
                self.estado.set_text(&a.aviso.unwrap_or_else(|| "Cajas agrupadas en una subconsulta: doble clic en ella para entrar.".into()));
            }
            Err(e) => {
                if let Some(app) = self.app.upgrade() {
                    app.avisos.mostrar(&e.to_string(), TipoAviso::Error);
                }
            }
        }
    }

    fn deshacer_subconsulta(self: &Rc<Self>, id: IdNodo) {
        let cat = self.catalogo();
        let r = constructor::deshacer_subconsulta(&mut self.actual_mut(), &cat, id);
        match r {
            Ok(()) => {
                self.reconstruir(true);
                self.estado.set_text("Subconsulta deshecha: sus cajas están ahora en este nivel.");
            }
            Err(e) => {
                if let Some(app) = self.app.upgrade() {
                    app.avisos.mostrar(&e.to_string(), TipoAviso::Error);
                }
            }
        }
    }

    /// Ejecuta solo una subconsulta (las primeras filas) para ver sus datos.
    fn ver_datos(self: &Rc<Self>, id: IdNodo) {
        let Some(mut s) = self.actual().nodo(id).and_then(|n| n.subconsulta.as_deref().cloned()) else { return };
        if s.limite.is_none() {
            s.limite = Some(200);
        }
        match constructor::generar_sql(&s, self.c.dialecto()) {
            Ok(sql) => self.ejecutar_texto(sql),
            Err(e) => {
                if let Some(app) = self.app.upgrade() {
                    app.avisos.mostrar(&format!("No se puede generar la subconsulta: {e}"), TipoAviso::Error);
                }
            }
        }
    }

    /// Marca o desmarca una caja para agrupar.
    pub(crate) fn elegir(self: &Rc<Self>, id: IdNodo) {
        {
            let mut s = self.seleccion.borrow_mut();
            match s.iter().position(|x| *x == id) {
                Some(i) => {
                    s.remove(i);
                }
                None => s.push(id),
            }
        }
        let s = self.seleccion.borrow().clone();
        for (nid, t) in self.tarjetas.borrow().iter() {
            if s.contains(nid) {
                t.caja.add_css_class("elegida");
            } else {
                t.caja.remove_css_class("elegida");
            }
        }
        self.elegir_refrescar();
    }

    /// Tablas reales cuyos índices hacen falta para el nivel actual.
    fn tablas_reales(&self) -> Vec<RefTabla> {
        let cat = self.catalogo();
        let mut v: Vec<RefTabla> = Vec::new();
        for n in &self.actual().tablas {
            for c in constructor::columnas_nodo(&cat, n) {
                if let Some((t, _)) = c.origen
                    && !v.contains(&t)
                {
                    v.push(t);
                }
            }
        }
        v
    }

    /// Pide al servidor los índices que falten.
    fn pedir_indices(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        for t in self.tablas_reales() {
            if self.indices.borrow().contains_key(&t) {
                continue;
            }
            self.indices.borrow_mut().insert(t.clone(), EstadoIndices::Pidiendo);
            let objeto = self.c.con_base(
                dbcontroler_motor::introspeccion::RefObjeto {
                    base: t.base.clone(),
                    esquema: t.esquema.clone(),
                    nombre: t.nombre.clone(),
                    tipo: dbcontroler_motor::introspeccion::TipoObjeto::Tabla,
                },
                self.base.as_deref(),
            );
            let pend = app.servicio.detalle_tabla(self.c.id, objeto);
            let yo = Rc::downgrade(self);
            glib::spawn_future_local(async move {
                let r = pend.await;
                let Some(p) = yo.upgrade() else { return };
                let estado = match r {
                    Ok(d) => {
                        let mut v: Vec<IndiceCat> = d
                            .indices
                            .iter()
                            .map(|i| IndiceCat {
                                nombre: i.nombre.clone(),
                                columnas: i.columnas.iter().map(|c| c.expresion.clone()).collect(),
                                unico: i.unico,
                                primario: i.primario,
                            })
                            .collect();
                        // La clave primaria, si el motor no la lista como índice.
                        if let Some(pk) = &d.clave_primaria
                            && !pk.columnas.is_empty()
                            && !v.iter().any(|i| i.primario || i.columnas == pk.columnas)
                        {
                            v.insert(
                                0,
                                IndiceCat { nombre: pk.nombre.clone().unwrap_or_else(|| "clave primaria".into()), columnas: pk.columnas.clone(), unico: true, primario: true },
                            );
                        }
                        EstadoIndices::Listos(v)
                    }
                    Err(_) => EstadoIndices::Fallo,
                };
                p.indices.borrow_mut().insert(t, estado);
                // Varias tablas llegan seguidas: se refresca una vez.
                if !p.t_indices.replace(true) {
                    let yo = Rc::downgrade(&p);
                    glib::idle_add_local_once(move || {
                        if let Some(p) = yo.upgrade() {
                            p.t_indices.set(false);
                            p.refrescar_indices();
                        }
                    });
                }
            });
        }
    }

    /// Índices conocidos de una tabla real.
    fn indices_de(&self, t: &RefTabla) -> Option<Vec<IndiceCat>> {
        match self.indices.borrow().get(t) {
            Some(EstadoIndices::Listos(v)) => Some(v.clone()),
            _ => None,
        }
    }

    /// Pone las marcas de índice en las tarjetas y recalcula los avisos.
    fn refrescar_indices(self: &Rc<Self>) {
        let cat = self.catalogo();
        let m = self.actual().clone();
        for n in &m.tablas {
            let cols = constructor::columnas_nodo(&cat, n);
            let tarjetas = self.tarjetas.borrow();
            let Some(t) = tarjetas.get(&n.id) else { continue };
            for (nombre, marca) in &t.marcas {
                let Some(c) = cols.iter().find(|c| &c.nombre == nombre) else { continue };
                let Some((tabla, oc)) = &c.origen else {
                    marca.set_text("");
                    marca.set_tooltip_text(Some("Columna calculada: no tiene índice"));
                    continue;
                };
                match self.indices_de(tabla) {
                    Some(ix) => {
                        let (texto, ayuda) = texto_marca(&ix, oc);
                        marca.set_text(&texto);
                        for clase in ["pk", "uq", "ix", "ix-parcial"] {
                            marca.remove_css_class(clase);
                        }
                        let clase = match texto.as_str() {
                            "PK" => "pk",
                            "UQ" => "uq",
                            "IX" => "ix",
                            "ix" => "ix-parcial",
                            _ => "",
                        };
                        if !clase.is_empty() {
                            marca.add_css_class(clase);
                        }
                        let de = if n.es_subconsulta() { format!("Sale de {}.{oc}\n", tabla.nombre) } else { String::new() };
                        marca.set_tooltip_text(Some(&format!("{de}{ayuda}")));
                        if let Some((_, cb)) = t.columnas.iter().find(|(x, _)| x == nombre) {
                            cb.set_tooltip_text(Some(&format!("{de}{ayuda}")));
                        }
                    }
                    None => {
                        marca.set_text(if c.en_clave_primaria { "PK" } else { "" });
                    }
                }
            }
        }
        let avisos = constructor::avisos_indices(&m, &cat, &|t: &RefTabla| self.indices_de(t));
        *self.avisos_indices.borrow_mut() = avisos;
        self.poner_avisos();
        self.lineas.queue_draw();
    }

    /// Problemas del modelo y avisos de índices bajo el SQL.
    fn poner_avisos(&self) {
        let cat = self.catalogo();
        let raiz = self.modelo.borrow().clone();
        let mut v = raiz.problemas();
        v.extend(constructor::problemas_columnas(&raiz, &cat));
        for a in self.avisos_indices.borrow().iter() {
            v.push(format!("Índices: {}", a.mensaje));
        }
        self.aviso.set_text(&v.join("\n"));
    }

    /// Ventana emergente con las tablas del catálogo y búsqueda.
    fn selector_tablas(self: &Rc<Self>) -> gtk::Popover {
        let pop = gtk::Popover::new();
        let caja = widgets::vbox(6);
        let buscar = gtk::SearchEntry::new();
        caja.append(&buscar);
        let lista = gtk::ListBox::new();
        lista.add_css_class("cristal");
        let s = gtk::ScrolledWindow::new();
        s.set_child(Some(&lista));
        s.set_min_content_height(300);
        s.set_min_content_width(300);
        caja.append(&s);
        pop.set_child(Some(&caja));
        let tablas: Rc<RefCell<Vec<RefTabla>>> = Rc::new(RefCell::new(Vec::new()));
        let rellenar = {
            let (yo, lista, tablas) = (Rc::downgrade(self), lista.clone(), tablas.clone());
            Rc::new(move |q: &str| {
                let Some(p) = yo.upgrade() else { return };
                while let Some(h) = lista.first_child() {
                    lista.remove(&h);
                }
                let q = normalizar(q);
                let cat = p.catalogo();
                let v: Vec<RefTabla> = cat.tablas.iter().filter(|t| normalizar(&t.tabla.nombre).contains(&q)).take(200).map(|t| t.tabla.clone()).collect();
                for t in &v {
                    let f = widgets::hbox(8);
                    f.append(&widgets::icono("view-grid-symbolic", 14));
                    f.append(&widgets::etiqueta(&t.nombre, &[]));
                    if let Some(e) = &t.esquema {
                        f.append(&widgets::etiqueta(e, &["tenue", "pequeno"]));
                    }
                    lista.append(&f);
                }
                *tablas.borrow_mut() = v;
            })
        };
        {
            // Al abrir, el campo vacío y la lista entera (no un texto viejo
            // con la lista sin filtrar).
            let (r, b) = (rellenar.clone(), buscar.clone());
            pop.connect_show(move |_| {
                b.set_text("");
                r("");
                b.grab_focus();
            });
            let r = rellenar.clone();
            buscar.connect_search_changed(move |b| r(&b.text()));
            // Intro añade la primera tabla de la lista (o la elegida); las
            // flechas bajan a la lista.
            let l = lista.clone();
            buscar.connect_activate(move |_| {
                if let Some(f) = l.selected_row().or_else(|| l.row_at_index(0)) {
                    f.activate();
                }
            });
            let l = lista.clone();
            let teclas = gtk::EventControllerKey::new();
            teclas.connect_key_pressed(move |_, tecla, _, _| {
                if matches!(tecla, gtk::gdk::Key::Down | gtk::gdk::Key::KP_Down)
                    && let Some(f) = l.row_at_index(0)
                {
                    l.select_row(Some(&f));
                    f.grab_focus();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            buscar.add_controller(teclas);
            let (yo, pop2) = (Rc::downgrade(self), pop.clone());
            lista.connect_row_activated(move |_, f| {
                let Some(p) = yo.upgrade() else { return };
                if let Some(t) = tablas.borrow().get(f.index() as usize).cloned() {
                    pop2.popdown();
                    let n = p.actual().tablas.len() as f32;
                    p.anadir_tabla(t, 40.0 + (n % 4.0) * 300.0, 30.0 + (n / 4.0).floor() * 260.0);
                }
            });
        }
        pop
    }

    fn anadir_tabla(self: &Rc<Self>, t: RefTabla, x: f32, y: f32) {
        let cat = self.catalogo();
        // Una tabla de otra base no se confunde con la del mismo nombre de
        // la base del constructor.
        let otra = match (&t.base, self.c.motor()) {
            (Some(b), dbcontroler_motor::Motor::SqlServer | dbcontroler_motor::Motor::Postgres) => {
                !self.base.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(b))
            }
            _ => false,
        };
        if otra {
            if let Some(app) = self.app.upgrade() {
                app.avisos.mostrar(
                    &format!(
                        "«{}» es de la base «{}» y este constructor trabaja en «{}»: ábralo desde esa tabla (menú del navegador)",
                        t.nombre,
                        t.base.as_deref().unwrap_or_default(),
                        self.base.as_deref().unwrap_or_default()
                    ),
                    TipoAviso::Error,
                );
            }
            return;
        }
        let Some(tc) = cat.tabla(t.esquema.as_deref(), &t.nombre) else {
            if let Some(app) = self.app.upgrade() {
                app.avisos.mostrar(&format!("«{}» no está en el catálogo", t.nombre), TipoAviso::Error);
            }
            return;
        };
        let r = tc.tabla.clone();
        let id = self.actual_mut().anadir_tabla(&cat, r, x, y);
        let unida = self.actual().uniones.iter().any(|u| u.izquierda == id || u.derecha == id);
        if self.actual().tablas.len() > 1 {
            self.estado.set_text(if unida {
                "Unida automáticamente por su clave foránea. Pulse el símbolo de la línea para cambiar el tipo de unión."
            } else {
                "Sin clave foránea con las otras tablas: arrastre una columna sobre la columna de la otra tabla para unirlas."
            });
        }
        self.reconstruir(true);
    }

    /// Vuelve a crear las tarjetas y las rejillas; si `generar`, también el SQL.
    fn reconstruir(self: &Rc<Self>, generar: bool) {
        while let Some(h) = self.fijo.first_child() {
            self.fijo.remove(&h);
        }
        self.tarjetas.borrow_mut().clear();
        self.validar_ruta();
        let cat = self.catalogo();
        let modelo = self.actual().clone();
        let elegidas = {
            let mut s = self.seleccion.borrow_mut();
            s.retain(|id| modelo.nodo(*id).is_some());
            s.clone()
        };
        for n in &modelo.tablas {
            let caja = gtk::Box::new(gtk::Orientation::Vertical, 0);
            caja.add_css_class("tarjeta-tabla");
            if n.es_subconsulta() {
                caja.add_css_class("tarjeta-subconsulta");
            }
            if elegidas.contains(&n.id) {
                caja.add_css_class("elegida");
            }
            let titulo = widgets::hbox(6);
            titulo.add_css_class("titulo-tabla");
            let l = gtk::Label::new(Some(&if n.es_subconsulta() { format!("⧉  {}", n.alias) } else { format!("{}  {}", n.tabla.nombre, n.alias) }));
            l.set_hexpand(true);
            l.set_xalign(0.0);
            l.set_ellipsize(gtk::pango::EllipsizeMode::End);
            titulo.append(&l);
            let quitar = gtk::Button::from_icon_name("window-close-symbolic");
            quitar.add_css_class("plano");
            quitar.set_tooltip_text(Some(if n.es_subconsulta() { "Quitar la subconsulta" } else { "Quitar la tabla" }));
            titulo.append(&quitar);
            caja.append(&titulo);
            if let Some(sub) = n.subconsulta.as_deref() {
                let r = widgets::etiqueta(&resumen_subconsulta(sub), &["resumen-subconsulta", "pequeno"]);
                r.set_xalign(0.0);
                r.set_wrap(true);
                r.set_max_width_chars(34);
                caja.append(&r);
                let acciones = widgets::hbox(2);
                acciones.add_css_class("acciones-subconsulta");
                for (icono, texto, ayuda, que) in [
                    ("go-next-symbolic", "Entrar", "Entrar en la subconsulta para editarla (o doble clic en el título)", 0),
                    ("media-playback-start-symbolic", "Datos", "Ver las primeras filas de esta subconsulta", 1),
                    ("edit-undo-symbolic", "Deshacer", "Deshacer la subconsulta: sus cajas pasan a este nivel", 2),
                ] {
                    let b = gtk::Button::new();
                    let c = widgets::hbox(4);
                    c.append(&widgets::icono(icono, 12));
                    c.append(&gtk::Label::new(Some(texto)));
                    b.set_child(Some(&c));
                    b.add_css_class("plano");
                    b.set_tooltip_text(Some(ayuda));
                    let (yo, id) = (Rc::downgrade(self), n.id);
                    b.connect_clicked(move |_| {
                        let Some(p) = yo.upgrade() else { return };
                        match que {
                            0 => {
                                let yo = Rc::downgrade(&p);
                                glib::idle_add_local_once(move || {
                                    if let Some(p) = yo.upgrade() {
                                        p.entrar(id);
                                    }
                                });
                            }
                            1 => p.ver_datos(id),
                            _ => {
                                let yo = Rc::downgrade(&p);
                                glib::idle_add_local_once(move || {
                                    if let Some(p) = yo.upgrade() {
                                        p.deshacer_subconsulta(id);
                                    }
                                });
                            }
                        }
                    });
                    acciones.append(&b);
                }
                caja.append(&acciones);
            }
            let mut columnas = Vec::new();
            let mut marcas = Vec::new();
            let cols = constructor::columnas_nodo(&cat, n);
            if cols.is_empty() && n.es_subconsulta() {
                let v = widgets::etiqueta("Aún no saca columnas: entre y añada tablas.", &["dim", "pequeno"]);
                v.set_margin_start(10);
                v.set_margin_top(4);
                caja.append(&v);
            }
            for col in &cols {
                let fila = widgets::hbox(4);
                let marcada = modelo.columnas.iter().any(|c| matches!(&c.expresion, Expresion::Columna(r) if r.nodo == n.id && r.columna == col.nombre));
                let cb = gtk::CheckButton::with_label(&col.nombre);
                cb.set_active(marcada);
                cb.set_hexpand(true);
                fila.append(&cb);
                let marca = widgets::etiqueta(if col.en_clave_primaria { "PK" } else { "" }, &["marca-indice"]);
                fila.append(&marca);
                let tipo = widgets::etiqueta(&col.tipo, &["tipo-columna"]);
                tipo.set_margin_end(8);
                fila.append(&tipo);
                caja.append(&fila);
                let (yo, id, nombre) = (Rc::downgrade(self), n.id, col.nombre.clone());
                cb.connect_toggled(move |b| {
                    if let Some(p) = yo.upgrade()
                        && !p.cambiando.get()
                    {
                        p.marcar_columna(id, &nombre, b.is_active());
                    }
                });
                self.arrastre_de_columna(&fila, &cb, n.id, &col.nombre);
                columnas.push((col.nombre.clone(), cb));
                marcas.push((col.nombre.clone(), marca));
            }
            let pie = widgets::hbox(0);
            pie.set_size_request(-1, 6);
            caja.append(&pie);
            caja.set_size_request(if n.es_subconsulta() { 250 } else { 220 }, -1);
            self.fijo.put(&caja, f64::from(n.x.max(0.0)), f64::from(n.y.max(0.0)));
            // Mover la tarjeta arrastrando el título.
            let arr = gtk::GestureDrag::new();
            let inicio = Rc::new(Cell::new((0.0f32, 0.0f32)));
            let (yo, id, i2) = (Rc::downgrade(self), n.id, inicio.clone());
            arr.connect_drag_begin(move |_, _, _| {
                if let Some(p) = yo.upgrade()
                    && let Some(n) = p.actual().nodo(id)
                {
                    i2.set((n.x, n.y));
                }
            });
            let (yo, id, caja2) = (Rc::downgrade(self), n.id, caja.clone());
            arr.connect_drag_update(move |_, dx, dy| {
                let Some(p) = yo.upgrade() else { return };
                let (x0, y0) = inicio.get();
                let (x, y) = ((x0 + dx as f32).max(0.0), (y0 + dy as f32).max(0.0));
                if let Some(n) = p.actual_mut().tablas.iter_mut().find(|n| n.id == id) {
                    n.x = x;
                    n.y = y;
                }
                p.fijo.move_(&caja2, f64::from(x), f64::from(y));
                p.lineas.queue_draw();
            });
            titulo.add_controller(arr);
            // Ctrl+clic elige la caja; doble clic entra en una subconsulta.
            let clic = gtk::GestureClick::new();
            let (yo, id, es_sub) = (Rc::downgrade(self), n.id, n.es_subconsulta());
            clic.connect_pressed(move |g, veces, _, _| {
                let Some(p) = yo.upgrade() else { return };
                let estado = g.current_event_state();
                if estado.contains(gtk::gdk::ModifierType::CONTROL_MASK) || estado.contains(gtk::gdk::ModifierType::SHIFT_MASK) {
                    p.elegir(id);
                } else if veces == 2 && es_sub {
                    let yo = Rc::downgrade(&p);
                    // Fuera del gesto: entrar reconstruye las tarjetas.
                    glib::idle_add_local_once(move || {
                        if let Some(p) = yo.upgrade() {
                            p.entrar(id);
                        }
                    });
                }
            });
            titulo.add_controller(clic);
            let (yo, id) = (Rc::downgrade(self), n.id);
            quitar.connect_clicked(move |_| {
                if let Some(p) = yo.upgrade() {
                    p.actual_mut().quitar_tabla(id);
                    p.seleccion.borrow_mut().retain(|x| *x != id);
                    p.reconstruir(true);
                }
            });
            self.tarjetas.borrow_mut().insert(n.id, Tarjeta { caja, columnas, marcas });
        }
        if modelo.tablas.is_empty() {
            let v = widgets::vacio(
                "applications-engineering-symbolic",
                if self.ruta.borrow().is_empty() { "Lienzo vacío" } else { "Subconsulta vacía" },
                "Arrastre aquí tablas desde el navegador o use «Añadir tabla». Las uniones por clave foránea se crean solas. «Nueva subconsulta» añade una caja que es un SELECT propio.",
                None,
            );
            v.set_size_request(600, 260);
            self.fijo.put(&v, 200.0, 40.0);
        }
        self.rellenar_columnas();
        self.rellenar_filtros();
        self.cambiando.set(true);
        self.distintas.set_active(modelo.distintas);
        self.limite.set_value(modelo.limite.unwrap_or(0) as f64);
        self.conector.set_selected(if modelo.filtro.conector == Conector::O { 1 } else { 0 });
        self.cambiando.set(false);
        self.rellenar_migas();
        self.elegir_refrescar();
        if generar {
            self.generar();
        }
        self.pedir_indices();
        self.refrescar_indices();
        let l = self.lineas.clone();
        glib::idle_add_local_once(move || l.queue_draw());
    }

    /// Estado del botón de agrupar según la selección.
    fn elegir_refrescar(&self) {
        let n = self.seleccion.borrow().len();
        self.agrupar.set_sensitive(n > 0);
        self.agrupar.set_label(&match n {
            0 => "Agrupar en subconsulta".to_string(),
            1 => "Agrupar 1 caja en subconsulta".to_string(),
            n => format!("Agrupar {n} cajas en subconsulta"),
        });
    }

    fn marcar_columna(self: &Rc<Self>, nodo: IdNodo, columna: &str, si: bool) {
        {
            let mut m = self.actual_mut();
            let es = |c: &ColumnaSalida| matches!(&c.expresion, Expresion::Columna(r) if r.nodo == nodo && r.columna == columna);
            if si {
                if !m.columnas.iter().any(es) {
                    m.columnas.push(ColumnaSalida {
                        expresion: Expresion::Columna(RefColumna { nodo, columna: columna.to_string() }),
                        agregado: None,
                        alias: None,
                        visible: true,
                    });
                }
            } else {
                m.columnas.retain(|c| !es(c));
            }
        }
        self.rellenar_columnas();
        self.generar();
    }

    fn texto_expresion(&self, e: &Expresion) -> String {
        let m = self.actual();
        match e {
            Expresion::Columna(r) => format!("{}.{}", m.nodo(r.nodo).map(|n| n.alias.clone()).unwrap_or_default(), r.columna),
            Expresion::Todas(Some(n)) => format!("{}.*", m.nodo(*n).map(|n| n.alias.clone()).unwrap_or_default()),
            Expresion::Todas(None) => "*".into(),
            Expresion::Libre(t) => t.clone(),
        }
    }

    fn rellenar_columnas(self: &Rc<Self>) {
        widgets::vaciar(&self.rej_columnas);
        let columnas = self.actual().columnas.clone();
        if columnas.is_empty() {
            self.rej_columnas.append(&widgets::etiqueta("Sin columnas marcadas: se verán todas (SELECT *). Marque columnas en las tarjetas.", &["dim", "pequeno"]));
            return;
        }
        let g = gtk::Grid::new();
        g.set_column_spacing(8);
        g.set_row_spacing(4);
        for (i, t) in ["Columna", "Alias", "Agregado", "Orden", "Visible", ""].iter().enumerate() {
            g.attach(&widgets::etiqueta(t, &["etiqueta-seccion"]), i as i32, 0, 1, 1);
        }
        for (i, c) in columnas.iter().enumerate() {
            let fila = i as i32 + 1;
            g.attach(&widgets::etiqueta(&self.texto_expresion(&c.expresion), &["monoespacio"]), 0, fila, 1, 1);
            let alias = widgets::entrada(c.alias.as_deref().unwrap_or(""), "alias");
            g.attach(&alias, 1, fila, 1, 1);
            let ag = widgets::desplegable(&AGREGADOS.iter().map(|a| a.1).collect::<Vec<_>>(), AGREGADOS.iter().position(|a| a.0 == c.agregado).unwrap_or(0) as u32);
            g.attach(&ag, 2, fila, 1, 1);
            let orden_actual = self.actual().orden.iter().find(|o| o.expresion == c.expresion).map(|o| if o.descendente { 2 } else { 1 }).unwrap_or(0);
            let orden = widgets::desplegable(&["—", "De menor a mayor", "De mayor a menor"], orden_actual);
            g.attach(&orden, 3, fila, 1, 1);
            let visible = gtk::CheckButton::new();
            visible.set_active(c.visible);
            g.attach(&visible, 4, fila, 1, 1);
            let quitar = widgets::boton_icono("list-remove-symbolic", "Quitar la columna");
            g.attach(&quitar, 5, fila, 1, 1);
            let yo = Rc::downgrade(self);
            alias.connect_changed(move |e| {
                if let Some(p) = yo.upgrade() {
                    let t = e.text().trim().to_string();
                    if let Some(c) = p.actual_mut().columnas.get_mut(i) {
                        c.alias = if t.is_empty() { None } else { Some(t) };
                    }
                    p.generar();
                }
            });
            let yo = Rc::downgrade(self);
            ag.connect_selected_notify(move |d| {
                if let Some(p) = yo.upgrade() {
                    if let Some(c) = p.actual_mut().columnas.get_mut(i) {
                        c.agregado = AGREGADOS[d.selected() as usize].0;
                    }
                    p.generar();
                }
            });
            let (yo, expr) = (Rc::downgrade(self), c.expresion.clone());
            orden.connect_selected_notify(move |d| {
                if let Some(p) = yo.upgrade() {
                    {
                        let mut m = p.actual_mut();
                        let agregado = m.columnas.get(i).and_then(|c| c.agregado);
                        m.orden.retain(|o| o.expresion != expr);
                        if d.selected() > 0 {
                            m.orden.push(Orden { expresion: expr.clone(), agregado, descendente: d.selected() == 2, nulos_primero: None });
                        }
                    }
                    p.generar();
                }
            });
            let yo = Rc::downgrade(self);
            visible.connect_toggled(move |b| {
                if let Some(p) = yo.upgrade() {
                    if let Some(c) = p.actual_mut().columnas.get_mut(i) {
                        c.visible = b.is_active();
                    }
                    p.generar();
                }
            });
            let (yo, expr) = (Rc::downgrade(self), c.expresion.clone());
            quitar.connect_clicked(move |_| {
                if let Some(p) = yo.upgrade() {
                    {
                        let mut m = p.actual_mut();
                        m.columnas.remove(i);
                        m.orden.retain(|o| o.expresion != expr);
                    }
                    p.reconstruir(true);
                }
            });
        }
        self.rej_columnas.append(&g);
    }

    /// Columnas de todas las tablas del lienzo (para los filtros).
    fn todas_las_columnas(&self) -> Vec<(RefColumna, String)> {
        let cat = self.catalogo();
        let m = self.actual();
        let mut v = Vec::new();
        for n in &m.tablas {
            for c in constructor::columnas_nodo(&cat, n) {
                v.push((RefColumna { nodo: n.id, columna: c.nombre.clone() }, format!("{}.{}", n.alias, c.nombre)));
            }
        }
        v
    }

    fn nuevo_filtro(self: &Rc<Self>) {
        let cols = self.todas_las_columnas();
        let Some((primera, _)) = cols.first().cloned() else {
            if let Some(app) = self.app.upgrade() {
                app.avisos.mostrar("Añada antes una tabla al lienzo", TipoAviso::Info);
            }
            return;
        };
        self.actual_mut().filtro.elementos.push(ElementoFiltro::Condicion(Condicion {
            izquierda: Expresion::Columna(primera),
            agregado: None,
            operador: Operador::Igual,
            valor: ValorFiltro::Texto(String::new()),
            desactivada: false,
        }));
        self.rellenar_filtros();
        self.abajo.set_current_page(Some(1));
    }

    fn rellenar_filtros(self: &Rc<Self>) {
        widgets::vaciar(&self.rej_filtros);
        let cols = self.todas_las_columnas();
        let nombres: Vec<&str> = cols.iter().map(|c| c.1.as_str()).collect();
        let elementos = self.actual().filtro.elementos.clone();
        if elementos.is_empty() {
            self.rej_filtros.append(&widgets::etiqueta("Sin filtros: se verán todas las filas.", &["dim", "pequeno"]));
        }
        for (i, e) in elementos.iter().enumerate() {
            let fila = widgets::hbox(8);
            match e {
                ElementoFiltro::Condicion(c) => {
                    let actual = match &c.izquierda {
                        Expresion::Columna(r) => cols.iter().position(|x| x.0 == *r),
                        _ => None,
                    };
                    match actual {
                        Some(pos) => {
                            let col = widgets::desplegable(&nombres, pos as u32);
                            col.set_enable_search(true);
                            fila.append(&col);
                            let (yo, cols2) = (Rc::downgrade(self), cols.clone());
                            col.connect_selected_notify(move |d| {
                                if let Some(p) = yo.upgrade() {
                                    if let Some(ElementoFiltro::Condicion(c)) = p.actual_mut().filtro.elementos.get_mut(i)
                                        && let Some(x) = cols2.get(d.selected() as usize)
                                    {
                                        c.izquierda = Expresion::Columna(x.0.clone());
                                    }
                                    p.generar();
                                }
                            });
                        }
                        None => fila.append(&widgets::etiqueta(&self.texto_expresion(&c.izquierda), &["monoespacio"])),
                    }
                    if c.valor == ValorFiltro::Ninguno && !matches!(c.operador, Operador::EsNulo | Operador::NoEsNulo) {
                        fila.append(&widgets::etiqueta("(condición escrita a mano)", &["tenue"]));
                    } else {
                        let op = widgets::desplegable(&OPERADORES.iter().map(|o| o.1).collect::<Vec<_>>(), OPERADORES.iter().position(|o| o.0 == c.operador).unwrap_or(0) as u32);
                        fila.append(&op);
                        let valor = widgets::entrada(&texto_valor(&c.valor), "valor");
                        valor.set_hexpand(true);
                        fila.append(&valor);
                        let (yo, v2) = (Rc::downgrade(self), valor.clone());
                        op.connect_selected_notify(move |d| {
                            if let Some(p) = yo.upgrade() {
                                if let Some(ElementoFiltro::Condicion(c)) = p.actual_mut().filtro.elementos.get_mut(i) {
                                    c.operador = OPERADORES[d.selected() as usize].0;
                                    c.valor = valor_de(c.operador, &v2.text());
                                }
                                p.generar();
                            }
                        });
                        let yo = Rc::downgrade(self);
                        valor.connect_changed(move |e| {
                            if let Some(p) = yo.upgrade() {
                                if let Some(ElementoFiltro::Condicion(c)) = p.actual_mut().filtro.elementos.get_mut(i) {
                                    c.valor = valor_de(c.operador, &e.text());
                                }
                                p.generar();
                            }
                        });
                    }
                }
                ElementoFiltro::Grupo(_) => fila.append(&widgets::etiqueta("(grupo de condiciones escrito en el SQL)", &["tenue"])),
            }
            let quitar = widgets::boton_icono("list-remove-symbolic", "Quitar el filtro");
            let yo = Rc::downgrade(self);
            quitar.connect_clicked(move |_| {
                if let Some(p) = yo.upgrade() {
                    p.actual_mut().filtro.elementos.remove(i);
                    p.rellenar_filtros();
                    p.generar();
                }
            });
            fila.append(&quitar);
            self.rej_filtros.append(&fila);
        }
    }

    /// Genera el SQL del modelo.
    fn generar(&self) {
        let m = self.modelo.borrow().clone();
        if m.tablas.is_empty() {
            self.cambiando.set(true);
            self.sql.poner_texto("");
            self.cambiando.set(false);
            self.aviso.set_text("");
            return;
        }
        // Los avisos de índices dependen de uniones y filtros.
        let cat = self.catalogo();
        let actual = self.actual().clone();
        *self.avisos_indices.borrow_mut() = constructor::avisos_indices(&actual, &cat, &|t: &RefTabla| self.indices_de(t));
        match constructor::generar_sql(&m, self.c.dialecto()) {
            Ok(s) => {
                self.cambiando.set(true);
                self.sql.poner_texto(&s);
                self.cambiando.set(false);
                self.poner_avisos();
            }
            Err(e) => self.aviso.set_text(&format!("No se puede generar: {e}")),
        }
        self.lineas.queue_draw();
    }

    /// Lee el SQL escrito a mano y, si se puede, actualiza el lienzo.
    fn desde_sql(self: &Rc<Self>, inicial: bool) {
        let texto = self.sql.texto();
        if texto.trim().is_empty() {
            return;
        }
        match constructor::desde_sql(self.c.dialecto(), &texto, Some(&self.catalogo())) {
            Ok(mut m) => {
                // Conservar las posiciones de las cajas que ya estaban.
                let antes = self.modelo.borrow().clone();
                conservar_posiciones(&mut m, &antes);
                // Las cajas se renumeran al leer el SQL: la subconsulta que
                // se editaba se busca por su alias en cada nivel y la
                // selección se vacía.
                let ruta = traducir_ruta(&antes, &self.ruta.borrow(), &m);
                *self.ruta.borrow_mut() = ruta;
                self.seleccion.borrow_mut().clear();
                *self.modelo.borrow_mut() = m;
                self.reconstruir(false);
                self.aviso.set_text("");
                if !inicial {
                    self.estado.set_text("Lienzo actualizado desde el SQL.");
                }
            }
            Err(e) => {
                self.aviso.set_text(&format!("El lienzo no puede representar este SQL: {e}. Puede ejecutarlo igualmente o abrirlo en el editor."));
                if inicial {
                    self.reconstruir(false);
                }
            }
        }
    }

    fn dibujar_lineas(&self, cr: &gtk::cairo::Context, p: &Paleta) {
        let m = self.actual();
        let tarjetas = self.tarjetas.borrow();
        let avisos = self.avisos_indices.borrow();
        for (i, u) in m.uniones.iter().enumerate() {
            let (Some(a), Some(b)) = (tarjetas.get(&u.izquierda), tarjetas.get(&u.derecha)) else { continue };
            let Some((x1, y1, x2, y2)) = self.extremos(a, b, u.parejas.first()) else { continue };
            let destacado = u.de_foranea;
            // Sin índice en ningún lado: discontinua y en rojo.
            let sin_indice = avisos.iter().any(|a| a.union == Some(i));
            dibujo::color(cr, if sin_indice { p.rojo } else if destacado { p.acento } else { p.naranja }, 0.85);
            cr.set_line_width(2.2);
            if sin_indice {
                cr.set_dash(&[7.0, 5.0], 0.0);
            }
            let c = ((x2 - x1).abs() / 2.0).max(50.0);
            let (s1, s2) = if x1 <= x2 { (1.0, -1.0) } else { (-1.0, 1.0) };
            cr.move_to(x1, y1);
            cr.curve_to(x1 + s1 * c, y1, x2 + s2 * c, y2, x2, y2);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
            let (mx, my) = ((x1 + x2) / 2.0, (y1 + y2) / 2.0);
            cr.arc(mx, my, 13.0, 0.0, std::f64::consts::TAU);
            dibujo::color4(cr, p.fondo_tarjeta);
            let _ = cr.fill_preserve();
            dibujo::color(cr, p.acento2, 1.0);
            cr.set_line_width(1.5);
            let _ = cr.stroke();
            let simbolo = UNIONES.iter().find(|x| x.0 == u.tipo).map(|x| x.1).unwrap_or("⋈");
            dibujo::color(cr, p.texto, 1.0);
            dibujo::texto_centrado(cr, mx, my, simbolo, "Sans Bold 11");
        }
    }

    /// Extremos de la línea entre dos tarjetas (a la altura de las columnas unidas).
    fn extremos(&self, a: &Tarjeta, b: &Tarjeta, pareja: Option<&(String, String)>) -> Option<(f64, f64, f64, f64)> {
        let ra = a.caja.compute_bounds(&self.fijo)?;
        let rb = b.caja.compute_bounds(&self.fijo)?;
        let y_de = |t: &Tarjeta, r: &gtk::graphene::Rect, col: Option<&String>| -> f64 {
            col.and_then(|c| t.columnas.iter().find(|x| &x.0 == c))
                .and_then(|(_, cb)| cb.compute_bounds(&self.fijo))
                .map(|b| f64::from(b.y() + b.height() / 2.0))
                .unwrap_or(f64::from(r.y() + 16.0))
        };
        let ya = y_de(a, &ra, pareja.map(|p| &p.0));
        let yb = y_de(b, &rb, pareja.map(|p| &p.1));
        let (ax0, ax1, bx0, bx1) = (f64::from(ra.x()), f64::from(ra.x() + ra.width()), f64::from(rb.x()), f64::from(rb.x() + rb.width()));
        Some(if ax1 <= bx0 { (ax1, ya, bx0, yb) } else if bx1 <= ax0 { (ax0, ya, bx1, yb) } else { (ax1, ya, bx1, yb) })
    }

    /// Una fila de columna se arrastra sobre otra columna para unirlas. El
    /// arrastre lleva `glib::Bytes` (no texto) para no confundirse con las
    /// tablas que llegan del navegador.
    fn arrastre_de_columna(self: &Rc<Self>, fila: &gtk::Box, etiqueta: &gtk::CheckButton, nodo: IdNodo, columna: &str) {
        let fuente = gtk::DragSource::new();
        fuente.set_actions(gtk::gdk::DragAction::COPY);
        let datos = format!("{nodo}\t{columna}");
        fuente.connect_prepare(move |_, _, _| Some(gtk::gdk::ContentProvider::for_value(&glib::Bytes::from(datos.as_bytes()).to_value())));
        let e = etiqueta.clone();
        fuente.connect_drag_begin(move |f, _| {
            f.set_icon(Some(&gtk::WidgetPaintable::new(Some(&e))), 0, 0);
        });
        fila.add_controller(fuente);
        let destino = gtk::DropTarget::new(glib::Bytes::static_type(), gtk::gdk::DragAction::COPY);
        let f2 = fila.clone();
        destino.connect_enter(move |_, _, _| {
            f2.add_css_class("destino-union");
            gtk::gdk::DragAction::COPY
        });
        let f2 = fila.clone();
        destino.connect_leave(move |_| f2.remove_css_class("destino-union"));
        let (yo, f2, columna) = (Rc::downgrade(self), fila.clone(), columna.to_string());
        destino.connect_drop(move |_, v, _, _| {
            f2.remove_css_class("destino-union");
            let Some(p) = yo.upgrade() else { return false };
            let Ok(b) = v.get::<glib::Bytes>() else { return false };
            let Some((origen, col_origen)) = std::str::from_utf8(&b).ok().and_then(|t| t.split_once('\t')) else { return false };
            let Ok(origen) = origen.parse::<IdNodo>() else { return false };
            let a = RefColumna { nodo: origen, columna: col_origen.to_string() };
            let b = RefColumna { nodo, columna: columna.clone() };
            let r = p.actual_mut().unir_columnas(&a, &b);
            match r {
                Ok(_) => {
                    let (aa, ab) = {
                        let m = p.actual();
                        (m.nodo(a.nodo).map(|n| n.alias.clone()).unwrap_or_default(), m.nodo(b.nodo).map(|n| n.alias.clone()).unwrap_or_default())
                    };
                    p.generar();
                    p.estado.set_text(&format!(
                        "Unidas {aa}.{} = {ab}.{}. Pulse el símbolo de la línea para elegir LEFT JOIN u otro tipo.",
                        a.columna, b.columna
                    ));
                    true
                }
                Err(e) => {
                    if let Some(app) = p.app.upgrade() {
                        app.avisos.mostrar(&e.to_string(), TipoAviso::Info);
                    }
                    false
                }
            }
        });
        fila.add_controller(destino);
    }

    fn clic_lienzo(self: &Rc<Self>, x: f64, y: f64) {
        let indice = {
            let m = self.actual();
            let t = self.tarjetas.borrow();
            m.uniones.iter().position(|u| {
                let (Some(a), Some(b)) = (t.get(&u.izquierda), t.get(&u.derecha)) else { return false };
                self.extremos(a, b, u.parejas.first()).is_some_and(|(x1, y1, x2, y2)| {
                    let (mx, my) = ((x1 + x2) / 2.0, (y1 + y2) / 2.0);
                    (x - mx).powi(2) + (y - my).powi(2) < 16.0 * 16.0
                })
            })
        };
        let Some(i) = indice else { return };
        // Explicación con los alias de las dos cajas.
        let (a, b, actual) = {
            let m = self.actual();
            let u = &m.uniones[i];
            let al = |id| m.nodo(id).map(|n| n.alias.clone()).unwrap_or_default();
            (al(u.izquierda), al(u.derecha), u.tipo)
        };
        let mut acciones: Vec<(String, &'static str, Rc<dyn Fn()>)> = UNIONES
            .iter()
            .map(|(t, s, _)| {
                let d = match t {
                    TipoUnion::Interna => format!("Solo las filas de {a} con pareja en {b} (INNER JOIN)"),
                    TipoUnion::Izquierda => format!("Todas las de {a}, tengan o no pareja en {b} (LEFT JOIN)"),
                    TipoUnion::Derecha => format!("Todas las de {b}, tengan o no pareja en {a} (RIGHT JOIN)"),
                    TipoUnion::Completa => format!("Todas las de {a} y todas las de {b} (FULL JOIN)"),
                    TipoUnion::Cruzada => format!("Cada fila de {a} con cada fila de {b} (CROSS JOIN)"),
                };
                let marca = if *t == actual { "✓ " } else { "" };
                let (yo, t) = (Rc::downgrade(self), *t);
                (
                    format!("{marca}{s}  {d}"),
                    "",
                    Rc::new(move || {
                        if let Some(p) = yo.upgrade() {
                            if let Some(u) = p.actual_mut().uniones.get_mut(i) {
                                u.tipo = t;
                            }
                            p.generar();
                        }
                    }) as Rc<dyn Fn()>,
                )
            })
            .collect();
        acciones.push(("-".into(), "", Rc::new(|| {})));
        let yo = Rc::downgrade(self);
        acciones.push((
            "!Quitar la unión".into(),
            "list-remove-symbolic",
            Rc::new(move || {
                if let Some(p) = yo.upgrade() {
                    p.actual_mut().uniones.remove(i);
                    p.generar();
                }
            }),
        ));
        widgets::menu_en(&self.fijo, x, y, acciones);
    }

    fn ejecutar(self: &Rc<Self>) {
        self.ejecutar_texto(self.sql.texto());
    }

    /// Ejecuta un SELECT en la base del constructor y lo enseña en
    /// «Resultado».
    fn ejecutar_texto(self: &Rc<Self>, sql: String) {
        let Some(app) = self.app.upgrade() else { return };
        if sql.trim().is_empty() {
            app.avisos.mostrar("Añada antes alguna tabla", TipoAviso::Info);
            return;
        }
        self.c.cerrar_esperas();
        let mut p = Peticion::new(sql);
        p.origen = OrigenPeticion::Constructor;
        // En la base del constructor (la de sus tablas).
        p.base = self.base.clone();
        let ej = app.servicio.ejecutar(self.c.id, p, Cupo::con(app.prefs.borrow().limite_filas.max(100)));
        self.abajo.set_current_page(Some(3));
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
                (Ok(r), None) => yo.estado.set_text(&format!(
                    "{} en {}",
                    crate::formato::plural(yo.resultado.len() as u64, "fila", "filas"),
                    crate::formato::duracion(r.duracion)
                )),
                (_, Some(e)) => {
                    let t = dbcontroler_motor::sql::errores::traducir(yo.c.dialecto(), &e, Some(&yo.catalogo()));
                    yo.estado.set_text(&format!("{}: {}", t.titulo, e.mensaje));
                }
                (Err(e), None) => yo.estado.set_text(&e.to_string()),
            }
        });
    }
}

impl Pestana for PestanaConstructor {
    fn raiz(&self) -> gtk::Widget {
        self.raiz.clone().upcast()
    }
    fn titulo(&self) -> String {
        match &self.base {
            Some(b) if !self.c.es_base_de_la_conexion(Some(b)) => format!("Constructor visual · {b}"),
            _ => "Constructor visual".into(),
        }
    }
    fn icono(&self) -> &'static str {
        "applications-engineering-symbolic"
    }
    fn conexion(&self) -> Option<IdConexion> {
        Some(self.c.id)
    }
    fn base(&self) -> Option<String> {
        self.base.clone()
    }
    fn accion(&self, nombre: &str) -> bool {
        let Some(app) = self.app.upgrade() else { return false };
        let Some(p) = app.pestana_como::<PestanaConstructor>(&self.raiz.clone().upcast()) else { return false };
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
    use dbcontroler_motor::Dialecto;

    #[test]
    fn la_ruta_sigue_a_la_subconsulta_por_su_alias() {
        let d = Dialecto::Sqlite;
        let cat = crate::pruebas::tienda();
        let sql = "SELECT * FROM (SELECT * FROM (SELECT * FROM clientes) y) x JOIN (SELECT * FROM pedidos) z ON z.cliente_id = x.id";
        let mut antes = constructor::desde_sql(d, sql, Some(&cat)).expect("modelo");
        // Ids distintos de los que dará la nueva lectura.
        for (k, n) in antes.tablas.iter_mut().enumerate() {
            n.id = 10 + k as u32;
        }
        let x = antes.tablas[0].id;
        let y = antes.tablas[0].subconsulta.as_deref().unwrap().tablas[0].id;
        let nuevo = constructor::desde_sql(d, sql, Some(&cat)).expect("modelo");
        let r = traducir_ruta(&antes, &[x, y], &nuevo);
        assert_eq!(nuevo.en_ruta(&r).map(|m| m.tablas[0].tabla.nombre.clone()), Some("clientes".into()));
        assert_eq!(traducir_ruta(&antes, &[99], &nuevo), Vec::<IdNodo>::new());
    }

    #[test]
    fn valores_de_filtro() {
        assert_eq!(valor_de(Operador::Igual, "12,5"), ValorFiltro::Numero("12.5".into()));
        assert_eq!(valor_de(Operador::Igual, "ES"), ValorFiltro::Texto("ES".into()));
        assert_eq!(valor_de(Operador::Igual, "007"), ValorFiltro::Texto("007".into()));
        assert_eq!(valor_de(Operador::En, "ES, PT"), ValorFiltro::Lista(vec!["ES".into(), "PT".into()]));
        assert_eq!(valor_de(Operador::Entre, "1 y 5"), ValorFiltro::Rango("1".into(), "5".into()));
        assert_eq!(valor_de(Operador::EsNulo, "x"), ValorFiltro::Ninguno);
        assert_eq!(texto_valor(&ValorFiltro::Rango("1".into(), "5".into())), "1 y 5");
    }

    #[test]
    fn tablas_arrastradas() {
        assert_eq!(tabla_arrastrada(Dialecto::Postgres, "public.pedidos"), Some(RefTabla::new(Some("public"), "pedidos")));
        assert_eq!(tabla_arrastrada(Dialecto::Sqlite, "\"líneas pedido\""), Some(RefTabla::new(None, "líneas pedido")));
        assert_eq!(tabla_arrastrada(Dialecto::Sqlite, ""), None);
        // Tres partes: la base no se pierde.
        assert_eq!(
            tabla_arrastrada(Dialecto::SqlServer, "CONTABILIDAD.dbo.Cola_Envios"),
            Some(RefTabla::en_base(Some("CONTABILIDAD"), Some("dbo"), "Cola_Envios"))
        );
        assert_eq!(tabla_arrastrada(Dialecto::SqlServer, "[CONT.2018].dbo.[Cola.Env]"), Some(RefTabla::en_base(Some("CONT.2018"), Some("dbo"), "Cola.Env")));
    }

    #[test]
    fn el_modelo_de_ejemplo_genera_sql() {
        let cat = crate::pruebas::tienda();
        let mut m = ModeloConsulta { agrupacion_automatica: true, ..ModeloConsulta::default() };
        m.anadir_tabla(&cat, RefTabla::new(None, "pedidos"), 0.0, 0.0);
        m.anadir_tabla(&cat, RefTabla::new(None, "clientes"), 300.0, 0.0);
        assert_eq!(m.uniones.len(), 1);
        let sql = constructor::generar_sql(&m, Dialecto::Sqlite).expect("sql");
        assert!(sql.contains("JOIN"));
    }
}
