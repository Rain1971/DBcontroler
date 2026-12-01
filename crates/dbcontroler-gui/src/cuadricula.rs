//! Cuadrícula de resultados virtualizada: un `GtkColumnView` sobre un
//! `GListModel` propio cuyo número de elementos es el de la
//! [`TablaResultados`] y que solo crea un objeto ligero (el índice) para
//! las filas visibles. Las celdas se reciclan y se pintan con
//! `GtkInscription`, así que aguanta millones de filas.
//!
//! Ordena y filtra en memoria (en un hilo aparte con muchas filas), copia
//! como TSV, CSV, JSON o INSERT, enseña el valor completo de una celda y,
//! si se le da una [`Edicion`] (tabla y clave de fila), permite editar en
//! línea: celdas modificadas en amarillo, filas nuevas en verde y borradas
//! tachadas en rojo, hasta que se guardan o se deshacen.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use dbcontroler_motor::edicion::{CambioFila, LoteCambios};
use dbcontroler_motor::resultado::{FiltroMemoria, OrdenMemoria, TablaResultados};
use dbcontroler_motor::sql::RefTabla;
use dbcontroler_motor::transferencia::{Formato, OpcionesExportacion};
use dbcontroler_motor::{Columna, Dialecto, Fila, TipoLogico, Valor};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::formato;
use crate::widgets;

// ───────────────────────────── Modelo virtual ─────────────────────────────

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct FilaObj {
        pub indice: Cell<u32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FilaObj {
        const NAME: &'static str = "DbcFila";
        type Type = super::FilaObj;
    }

    impl ObjectImpl for FilaObj {}

    #[derive(Default)]
    pub struct ModeloFilas {
        pub n: Cell<u32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ModeloFilas {
        const NAME: &'static str = "DbcModeloFilas";
        type Type = super::ModeloFilas;
        type Interfaces = (gtk::gio::ListModel,);
    }

    impl ObjectImpl for ModeloFilas {}

    impl ListModelImpl for ModeloFilas {
        fn item_type(&self) -> glib::Type {
            super::FilaObj::static_type()
        }
        fn n_items(&self) -> u32 {
            self.n.get()
        }
        fn item(&self, position: u32) -> Option<glib::Object> {
            (position < self.n.get()).then(|| super::FilaObj::new(position).upcast())
        }
    }
}

glib::wrapper! {
    /// Fila visible (solo su índice).
    pub struct FilaObj(ObjectSubclass<imp::FilaObj>);
}

impl FilaObj {
    fn new(i: u32) -> Self {
        let o: FilaObj = glib::Object::new();
        o.imp().indice.set(i);
        o
    }
    pub fn indice(&self) -> usize {
        self.imp().indice.get() as usize
    }
}

glib::wrapper! {
    /// Modelo con tantas filas como la tabla en memoria.
    pub struct ModeloFilas(ObjectSubclass<imp::ModeloFilas>) @implements gtk::gio::ListModel;
}

impl ModeloFilas {
    fn new() -> Self {
        glib::Object::new()
    }

    /// Cambia el número de filas avisando a la vista.
    fn poner(&self, n: usize) {
        let n = n.min(u32::MAX as usize) as u32;
        let antes = self.imp().n.get();
        if n == antes {
            return;
        }
        self.imp().n.set(n);
        if n > antes {
            self.items_changed(antes, 0, n - antes);
        } else {
            self.items_changed(0, antes, n);
        }
    }

    fn refrescar_todo(&self) {
        let n = self.imp().n.get();
        self.items_changed(0, n, n);
    }
}

// ───────────────────────────── Edición ─────────────────────────────

/// Tabla y clave para editar en línea.
#[derive(Debug, Clone)]
pub struct Edicion {
    pub tabla: RefTabla,
    pub clave: Vec<String>,
}

/// Cambios pendientes (por índice original de fila).
#[derive(Debug, Default, Clone)]
pub struct Cambios {
    pub modificadas: BTreeMap<usize, BTreeMap<usize, Valor>>,
    pub nuevas: BTreeSet<usize>,
    pub borradas: BTreeSet<usize>,
}

impl Cambios {
    pub fn vacio(&self) -> bool {
        self.modificadas.is_empty() && self.nuevas.is_empty() && self.borradas.is_empty()
    }

    pub fn resumen(&self) -> String {
        let n = self.nuevas.iter().filter(|i| !self.borradas.contains(i)).count();
        let m = self.modificadas.keys().filter(|i| !self.nuevas.contains(i) && !self.borradas.contains(i)).count();
        let b = self.borradas.iter().filter(|i| !self.nuevas.contains(i)).count();
        let mut partes = Vec::new();
        if m > 0 {
            partes.push(formato::plural(m as u64, "fila modificada", "filas modificadas"));
        }
        if n > 0 {
            partes.push(formato::plural(n as u64, "fila nueva", "filas nuevas"));
        }
        if b > 0 {
            partes.push(formato::plural(b as u64, "fila borrada", "filas borradas"));
        }
        partes.join(", ")
    }

    /// Filas afectadas en total (para concordar el verbo).
    pub fn filas(&self) -> usize {
        let n = self.nuevas.iter().filter(|i| !self.borradas.contains(i)).count();
        let m = self.modificadas.keys().filter(|i| !self.nuevas.contains(i) && !self.borradas.contains(i)).count();
        let b = self.borradas.iter().filter(|i| !self.nuevas.contains(i)).count();
        n + m + b
    }
}

// ───────────────────────────── Cuadrícula ─────────────────────────────

/// Cuadrícula de resultados.
pub struct Cuadricula {
    pub raiz: gtk::Box,
    /// Barra superior (quien la usa puede añadir botones).
    pub barra: gtk::Box,
    pub vista: gtk::ColumnView,
    modelo: ModeloFilas,
    pub seleccion: gtk::MultiSelection,
    pub datos: Rc<RefCell<TablaResultados>>,
    columnas_vista: RefCell<Vec<gtk::ColumnViewColumn>>,
    edicion: RefCell<Option<Edicion>>,
    pub cambios: RefCell<Cambios>,
    ocupada: Cell<bool>,
    pendientes: RefCell<Vec<Vec<Fila>>>,
    filtro: gtk::SearchEntry,
    info: gtk::Label,
    pila: gtk::Stack,
    anchos_hechos: Cell<bool>,
    ignorar_orden: Cell<bool>,
    /// Celda elegida (fila visible, columna).
    celda: Cell<Option<(usize, usize)>>,
    /// Aviso cuando cambian los cambios pendientes.
    pub al_editar: RefCell<Option<Rc<dyn Fn()>>>,
    /// Orden en el servidor: recibe (columna, descendente) y devuelve si lo
    /// ha hecho (si no, se ordena en memoria).
    pub al_ordenar_servidor: RefCell<Option<Rc<dyn Fn(usize, bool) -> bool>>>,
    /// Nombre de la tabla para los INSERT copiados.
    pub tabla_insert: RefCell<Option<RefTabla>>,
    pub dialecto: Cell<Dialecto>,
}

impl Cuadricula {
    pub fn new(dialecto: Dialecto) -> Rc<Cuadricula> {
        let modelo = ModeloFilas::new();
        let seleccion = gtk::MultiSelection::new(Some(modelo.clone()));
        let vista = gtk::ColumnView::new(Some(seleccion.clone()));
        vista.add_css_class("cristal");
        vista.add_css_class("cuadricula");
        vista.set_show_row_separators(false);
        vista.set_show_column_separators(false);
        vista.set_reorderable(true);
        // El foco del teclado va de celda en celda (para editar con F2).
        vista.set_tab_behavior(gtk::ListTabBehavior::Cell);
        let desplazable = gtk::ScrolledWindow::new();
        desplazable.set_child(Some(&vista));
        desplazable.set_vexpand(true);
        desplazable.set_hexpand(true);

        let barra = widgets::hbox(6);
        barra.add_css_class("barra-herramientas");
        let info = widgets::etiqueta("", &["dim", "numero"]);
        let filtro = gtk::SearchEntry::new();
        filtro.set_placeholder_text(Some("Filtrar filas…"));
        filtro.set_width_chars(22);
        let vacio = widgets::vacio(
            "view-list-symbolic",
            "Sin filas",
            "La consulta no ha devuelto ninguna fila. Pruebe a quitar filtros o condiciones.",
            None,
        );
        let pila = gtk::Stack::new();
        pila.add_named(&desplazable, Some("filas"));
        pila.add_named(&vacio, Some("vacio"));
        pila.set_vexpand(true);
        let raiz = widgets::vbox(0);
        raiz.append(&barra);
        raiz.append(&pila);

        let c = Rc::new(Cuadricula {
            raiz,
            barra,
            vista,
            modelo,
            seleccion,
            datos: Rc::new(RefCell::new(TablaResultados::new(Arc::from(Vec::<Columna>::new())))),
            columnas_vista: RefCell::new(Vec::new()),
            edicion: RefCell::new(None),
            cambios: RefCell::new(Cambios::default()),
            ocupada: Cell::new(false),
            pendientes: RefCell::new(Vec::new()),
            filtro,
            info,
            pila,
            anchos_hechos: Cell::new(false),
            ignorar_orden: Cell::new(false),
            celda: Cell::new(None),
            al_editar: RefCell::new(None),
            al_ordenar_servidor: RefCell::new(None),
            tabla_insert: RefCell::new(None),
            dialecto: Cell::new(dialecto),
        });
        c.montar_barra();
        c.conectar();
        c
    }

    fn montar_barra(self: &Rc<Self>) {
        self.barra.append(&self.info);
        self.barra.append(&widgets::relleno());
        self.barra.append(&self.filtro);
        let yo = Rc::downgrade(self);
        let accion = |f: fn(&Rc<Cuadricula>)| -> Rc<dyn Fn()> {
            let yo = yo.clone();
            Rc::new(move || {
                if let Some(c) = yo.upgrade() {
                    f(&c);
                }
            })
        };
        let copiar = widgets::boton_menu(
            "edit-copy-symbolic",
            None,
            "Copiar las filas elegidas (o todas)",
            vec![
                ("Copiar como TSV con cabecera".into(), "edit-copy-symbolic", accion(|c| c.copiar_como("tsv"))),
                ("Copiar como CSV".into(), "x-office-spreadsheet-symbolic", accion(|c| c.copiar_como("csv"))),
                ("Copiar como JSON".into(), "text-x-generic-symbolic", accion(|c| c.copiar_como("json"))),
                ("Copiar como INSERT".into(), "document-edit-symbolic", accion(|c| c.copiar_como("insert"))),
                ("-".into(), "", Rc::new(|| {})),
                ("Copiar el valor de la celda".into(), "edit-paste-symbolic", accion(|c| c.copiar_celda())),
            ],
        );
        self.barra.append(&copiar);
        let ver = widgets::boton_icono("view-reveal-symbolic", "Ver el valor completo de la celda elegida");
        {
            let yo = yo.clone();
            ver.connect_clicked(move |b| {
                if let Some(c) = yo.upgrade() {
                    c.ver_valor(b.upcast_ref());
                }
            });
        }
        self.barra.append(&ver);
    }

    fn conectar(self: &Rc<Self>) {
        // Filtro rápido con espera.
        let yo = Rc::downgrade(self);
        self.filtro.connect_search_changed(move |_| {
            if let Some(c) = yo.upgrade() {
                c.aplicar_vista();
            }
        });
        // Orden al pulsar las cabeceras.
        if let Some(s) = self.vista.sorter().and_downcast::<gtk::ColumnViewSorter>() {
            let yo = Rc::downgrade(self);
            let f = move |_: &gtk::ColumnViewSorter| {
                if let Some(c) = yo.upgrade()
                    && !c.ignorar_orden.get()
                {
                    let c2 = c.clone();
                    glib::idle_add_local_once(move || c2.al_cambiar_orden());
                }
            };
            let f2 = f.clone();
            s.connect_primary_sort_column_notify(f);
            s.connect_primary_sort_order_notify(f2);
        }
        // Teclas: F2 o Intro editan la celda con el foco, Supr marca para
        // borrar, Ctrl+0 pone NULL, Ctrl+Mayús+C copia.
        let teclas = gtk::EventControllerKey::new();
        let yo = Rc::downgrade(self);
        teclas.connect_key_pressed(move |_, tecla, _, m| {
            let Some(c) = yo.upgrade() else { return glib::Propagation::Proceed };
            let ctrl = m.contains(gtk::gdk::ModifierType::CONTROL_MASK);
            let mayus = m.contains(gtk::gdk::ModifierType::SHIFT_MASK);
            if let Some((f, j, l)) = c.celda_enfocada() {
                c.celda.set(Some((f, j)));
                if matches!(tecla, gtk::gdk::Key::F2 | gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter) && !ctrl {
                    if c.editable() {
                        c.editar_celda(&l, f, j);
                    } else {
                        c.ver_valor(l.upcast_ref());
                    }
                    return glib::Propagation::Stop;
                }
            }
            match tecla {
                gtk::gdk::Key::Delete if c.editable() => {
                    c.marcar_borradas();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::_0 if ctrl && c.editable() => {
                    if let Some((f, col)) = c.celda.get() {
                        c.poner_valor(f, col, Valor::Nulo);
                    }
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::C | gtk::gdk::Key::c if ctrl && mayus => {
                    c.copiar_como("tsv");
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        self.vista.add_controller(teclas);
    }

    // ───────────── Datos ─────────────

    /// Empieza un resultado nuevo con estas columnas.
    pub fn poner_columnas(self: &Rc<Self>, columnas: Arc<[Columna]>) {
        self.modelo.poner(0);
        *self.datos.borrow_mut() = TablaResultados::new(columnas.clone());
        *self.cambios.borrow_mut() = Cambios::default();
        self.pendientes.borrow_mut().clear();
        self.anchos_hechos.set(false);
        self.celda.set(None);
        self.ignorar_orden.set(true);
        for c in self.columnas_vista.borrow_mut().drain(..) {
            self.vista.remove_column(&c);
        }
        // Número de fila.
        let fabrica = gtk::SignalListItemFactory::new();
        fabrica.connect_setup(|_, o| {
            let Some(li) = o.downcast_ref::<gtk::ListItem>() else { return };
            let l = gtk::Inscription::new(None);
            l.add_css_class("numero-fila");
            l.set_xalign(1.0);
            li.set_child(Some(&l));
        });
        fabrica.connect_bind(|_, o| {
            let Some(li) = o.downcast_ref::<gtk::ListItem>() else { return };
            if let Some(l) = li.child().and_downcast::<gtk::Inscription>() {
                l.set_text(Some(&(li.position() + 1).to_string()));
            }
        });
        let numero = gtk::ColumnViewColumn::new(Some("#"), Some(fabrica));
        numero.set_fixed_width(56);
        self.vista.append_column(&numero);
        self.columnas_vista.borrow_mut().push(numero);
        for (j, col) in columnas.iter().enumerate() {
            let columna = self.crear_columna(j, col);
            self.vista.append_column(&columna);
            self.columnas_vista.borrow_mut().push(columna);
        }
        self.vista.sort_by_column(None::<&gtk::ColumnViewColumn>, gtk::SortType::Ascending);
        self.ignorar_orden.set(false);
        self.filtro.set_text("");
        self.actualizar_info();
    }

    fn crear_columna(self: &Rc<Self>, j: usize, col: &Columna) -> gtk::ColumnViewColumn {
        let fabrica = gtk::SignalListItemFactory::new();
        let yo = Rc::downgrade(self);
        let numerico = matches!(col.tipo, TipoLogico::Entero | TipoLogico::Decimal | TipoLogico::Real);
        fabrica.connect_setup(move |_, o| {
            let Some(li) = o.downcast_ref::<gtk::ListItem>() else { return };
            let l = gtk::Inscription::new(None);
            l.set_hexpand(true);
            if numerico {
                l.set_xalign(1.0);
            }
            l.set_min_chars(3);
            li.set_child(Some(&l));
            let clic = gtk::GestureClick::new();
            clic.set_button(0);
            let li_debil = li.downgrade();
            let yo2 = yo.clone();
            let l2 = l.clone();
            clic.connect_pressed(move |g, n, x, y| {
                let (Some(c), Some(li)) = (yo2.upgrade(), li_debil.upgrade()) else { return };
                let fila = li.position() as usize;
                c.celda.set(Some((fila, j)));
                if g.current_button() == 3 {
                    c.menu_celda(&l2, fila, j, x, y);
                } else if n == 2 {
                    if c.editable() {
                        c.editar_celda(&l2, fila, j);
                    } else {
                        c.ver_valor(l2.upcast_ref());
                    }
                }
            });
            l.add_controller(clic);
        });
        let yo = Rc::downgrade(self);
        fabrica.connect_bind(move |_, o| {
            let Some(c) = yo.upgrade() else { return };
            let Some(li) = o.downcast_ref::<gtk::ListItem>() else { return };
            let (Some(l), Some(obj)) = (li.child().and_downcast::<gtk::Inscription>(), li.item().and_downcast::<FilaObj>()) else {
                return;
            };
            c.pintar_celda(&l, obj.indice(), j);
        });
        // El título de la columna no interpreta mnemónicos: tal cual.
        let columna = gtk::ColumnViewColumn::new(Some(&col.nombre), Some(fabrica));
        columna.set_resizable(true);
        columna.set_sorter(Some(&gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal)));
        columna.set_fixed_width(120);
        columna
    }

    /// Celda con el foco del teclado: (fila, columna, etiqueta). Cada
    /// etiqueta lleva en su nombre la posición que pinta.
    fn celda_enfocada(&self) -> Option<(usize, usize, gtk::Inscription)> {
        let foco = self.vista.root()?.focus()?;
        let mut w = Some(foco);
        while let Some(x) = w {
            if let Some(l) = x.first_child().and_downcast::<gtk::Inscription>()
                && let Some((f, j)) = l.widget_name().strip_prefix("celda:").and_then(|r| r.split_once(':'))
                && let (Ok(f), Ok(j)) = (f.parse(), j.parse())
            {
                return Some((f, j, l));
            }
            if x == *self.vista.upcast_ref::<gtk::Widget>() {
                break;
            }
            w = x.parent();
        }
        None
    }

    fn pintar_celda(&self, l: &gtk::Inscription, fila: usize, j: usize) {
        l.set_widget_name(&format!("celda:{fila}:{j}"));
        let datos = self.datos.borrow();
        let Some(f) = datos.fila(fila) else {
            l.set_text(None);
            return;
        };
        let original = datos.indice_original(fila).unwrap_or(fila);
        let cambios = self.cambios.borrow();
        let modificado = cambios.modificadas.get(&original).and_then(|m| m.get(&j));
        let v = modificado.unwrap_or_else(|| f.get(j).unwrap_or(&Valor::Nulo));
        let (texto, clase) = texto_celda(v);
        l.set_text(Some(&texto));
        let mut clases = vec!["celda", clase];
        if cambios.borradas.contains(&original) {
            clases.push("borrada");
        } else if cambios.nuevas.contains(&original) {
            clases.push("nueva");
        } else if modificado.is_some() {
            clases.push("modificada");
        }
        l.set_css_classes(&clases);
        if texto.chars().count() > 60 {
            l.set_tooltip_text(Some(&formato::recortar(&v.mostrar(), 600)));
        } else {
            l.set_tooltip_text(None);
        }
    }

    /// Añade un lote de filas (si está ordenando, lo guarda para después).
    pub fn anadir(&self, filas: Vec<Fila>) {
        if self.ocupada.get() {
            self.pendientes.borrow_mut().push(filas);
            return;
        }
        let n = {
            let mut d = self.datos.borrow_mut();
            d.anadir(filas);
            d.len()
        };
        self.modelo.poner(n);
        if !self.anchos_hechos.get() && n > 0 {
            self.anchos_hechos.set(true);
            self.calcular_anchos();
        }
        self.actualizar_info();
    }

    /// Marca el final del resultado.
    pub fn terminar(&self, incompleta: bool) {
        self.datos.borrow_mut().incompleta = incompleta;
        if !self.anchos_hechos.get() {
            self.anchos_hechos.set(true);
            self.calcular_anchos();
        }
        self.actualizar_info();
    }

    pub fn len(&self) -> usize {
        self.datos.borrow().len()
    }

    pub fn bytes(&self) -> usize {
        self.datos.borrow().bytes_estimados()
    }

    pub fn columnas(&self) -> Arc<[Columna]> {
        self.datos.borrow().columnas.clone()
    }

    fn actualizar_info(&self) {
        let d = self.datos.borrow();
        let mut t = if d.len() == d.total() {
            formato::plural(d.total() as u64, "fila", "filas")
        } else {
            format!("{} de {}", formato::numero(d.len() as u64), formato::plural(d.total() as u64, "fila", "filas"))
        };
        if d.incompleta {
            t.push_str(" (hay más)");
        }
        self.info.set_text(&t);
        let vacia = d.total() == 0 && !d.columnas.is_empty();
        self.pila.set_visible_child_name(if vacia { "vacio" } else { "filas" });
    }

    /// Anchos de columna según las primeras 200 filas.
    fn calcular_anchos(&self) {
        let d = self.datos.borrow();
        let cols = self.columnas_vista.borrow();
        for (j, col) in d.columnas.iter().enumerate() {
            let mut max = col.nombre.chars().count().max(4);
            for i in 0..d.len().min(200) {
                if let Some(v) = d.fila(i).and_then(|f| f.get(j)) {
                    max = max.max(texto_celda(v).0.chars().count());
                }
            }
            let ancho = (max.min(48) as i32) * 8 + 26;
            if let Some(c) = cols.get(j + 1) {
                c.set_fixed_width(ancho.max(60));
            }
        }
    }

    // ───────────── Orden y filtro ─────────────

    fn al_cambiar_orden(self: &Rc<Self>) {
        let Some(s) = self.vista.sorter().and_downcast::<gtk::ColumnViewSorter>() else { return };
        let Some(col) = s.primary_sort_column() else {
            self.aplicar_vista();
            return;
        };
        let Some(j) = self.columnas_vista.borrow().iter().position(|c| *c == col) else { return };
        if j == 0 {
            return;
        }
        let desc = s.primary_sort_order() == gtk::SortType::Descending;
        let servidor = self.al_ordenar_servidor.borrow().clone();
        if let Some(f) = servidor
            && self.datos.borrow().incompleta
            && f(j - 1, desc)
        {
            return;
        }
        self.aplicar_vista();
    }

    fn orden_actual(&self) -> Vec<OrdenMemoria> {
        let Some(s) = self.vista.sorter().and_downcast::<gtk::ColumnViewSorter>() else { return vec![] };
        let Some(col) = s.primary_sort_column() else { return vec![] };
        let Some(j) = self.columnas_vista.borrow().iter().position(|c| *c == col) else { return vec![] };
        if j == 0 {
            return vec![];
        }
        vec![OrdenMemoria { columna: j - 1, descendente: s.primary_sort_order() == gtk::SortType::Descending }]
    }

    /// Ordena y filtra en memoria (en un hilo si hay muchas filas).
    pub fn aplicar_vista(self: &Rc<Self>) {
        if !self.cambios.borrow().vacio() {
            self.ignorar_orden.set(true);
            self.vista.sort_by_column(None::<&gtk::ColumnViewColumn>, gtk::SortType::Ascending);
            self.ignorar_orden.set(false);
            self.info.set_text("Guarde o deshaga los cambios antes de ordenar o filtrar");
            return;
        }
        if self.ocupada.get() {
            return;
        }
        let orden = self.orden_actual();
        let texto = self.filtro.text().trim().to_string();
        let filtros = if texto.is_empty() { vec![] } else { vec![FiltroMemoria::Texto(texto)] };
        if self.datos.borrow().total() < 50_000 {
            self.datos.borrow_mut().aplicar_vista(&orden, &filtros);
            let n = self.datos.borrow().len();
            self.modelo.poner(n);
            self.modelo.refrescar_todo();
            self.actualizar_info();
            return;
        }
        // Con muchas filas se ordena en otro hilo con la tabla prestada.
        self.ocupada.set(true);
        self.info.set_text("Ordenando…");
        let columnas = self.datos.borrow().columnas.clone();
        let tabla = std::mem::replace(&mut *self.datos.borrow_mut(), TablaResultados::new(columnas));
        self.modelo.poner(0);
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let mut t = tabla;
            t.aplicar_vista(&orden, &filtros);
            let _ = tx.send_blocking(t);
        });
        let yo = self.clone();
        glib::spawn_future_local(async move {
            if let Ok(t) = rx.recv().await {
                *yo.datos.borrow_mut() = t;
            }
            yo.ocupada.set(false);
            let pendientes: Vec<Vec<Fila>> = yo.pendientes.borrow_mut().drain(..).collect();
            for p in pendientes {
                yo.datos.borrow_mut().anadir(p);
            }
            let n = yo.datos.borrow().len();
            yo.modelo.poner(n);
            yo.modelo.refrescar_todo();
            yo.actualizar_info();
        });
    }

    // ───────────── Selección y copia ─────────────

    /// Filas visibles elegidas (todas si no hay ninguna elegida).
    pub fn filas_elegidas(&self) -> Vec<usize> {
        let sel = self.seleccion.selection();
        let n = sel.size();
        if n == 0 {
            return (0..self.len()).collect();
        }
        let mut r = Vec::with_capacity(n as usize);
        if let Some((mut it, primero)) = gtk::BitsetIter::init_first(&sel) {
            r.push(primero as usize);
            for i in &mut it {
                r.push(i as usize);
            }
        }
        r
    }

    /// Texto de las filas elegidas en un formato.
    pub fn texto_como(&self, formato_copia: &str) -> Result<String, String> {
        let datos = self.datos.borrow();
        let filas: Vec<Fila> = self.filas_elegidas().into_iter().filter_map(|i| datos.fila(i).cloned()).collect();
        let (f, tsv) = match formato_copia {
            "csv" => (Formato::Csv, false),
            "json" => (Formato::Json, false),
            "insert" => (Formato::SqlInsert, false),
            _ => (Formato::Csv, true),
        };
        let mut op = OpcionesExportacion::new(f, self.dialecto.get());
        if tsv {
            op.csv.separador = b'\t';
        }
        op.json_legible = true;
        op.tabla_insert = self.tabla_insert.borrow().clone().or_else(|| Some(RefTabla::new(None, "tabla")));
        let bufer = Bufer::default();
        let mut e = dbcontroler_motor::transferencia::escritor(Box::new(bufer.clone()), &op).map_err(|e| e.to_string())?;
        e.empezar(&datos.columnas).map_err(|e| e.to_string())?;
        e.escribir(&filas).map_err(|e| e.to_string())?;
        e.terminar().map_err(|e| e.to_string())?;
        let bytes = bufer.0.lock().map(|b| b.clone()).unwrap_or_default();
        Ok(String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}').to_string())
    }

    pub fn copiar_como(&self, formato_copia: &str) {
        match self.texto_como(formato_copia) {
            Ok(t) => {
                widgets::copiar(&self.vista, &t);
                self.info.set_text(&format!("Copiado ({})", formato::plural(self.filas_elegidas().len() as u64, "fila", "filas")));
            }
            Err(e) => self.info.set_text(&format!("No se pudo copiar: {e}")),
        }
    }

    fn valor_celda(&self, fila: usize, j: usize) -> Option<Valor> {
        let datos = self.datos.borrow();
        let original = datos.indice_original(fila)?;
        if let Some(v) = self.cambios.borrow().modificadas.get(&original).and_then(|m| m.get(&j)) {
            return Some(v.clone());
        }
        datos.fila(fila).and_then(|f| f.get(j).cloned())
    }

    fn copiar_celda(&self) {
        if let Some((f, j)) = self.celda.get()
            && let Some(v) = self.valor_celda(f, j)
        {
            widgets::copiar(&self.vista, &v.mostrar());
            self.info.set_text("Valor copiado");
        }
    }

    /// Ventana emergente con el valor completo de la celda elegida.
    pub fn ver_valor(&self, ancla: &gtk::Widget) {
        let Some((f, j)) = self.celda.get() else {
            self.info.set_text("Elija antes una celda");
            return;
        };
        let Some(v) = self.valor_celda(f, j) else { return };
        let nombre = self.datos.borrow().columnas.get(j).map(|c| c.nombre.clone()).unwrap_or_default();
        let caja = widgets::vbox(8);
        caja.set_margin_top(6);
        caja.set_margin_bottom(6);
        caja.set_margin_start(6);
        caja.set_margin_end(6);
        caja.append(&widgets::etiqueta(&nombre, &["titulo-tarjeta"]));
        let imagen = match &v {
            Valor::Binario(b) => gtk::gdk::Texture::from_bytes(&glib::Bytes::from(b)).ok(),
            _ => None,
        };
        match imagen {
            Some(t) => {
                let p = gtk::Picture::for_paintable(&t);
                p.set_size_request(320, 240);
                caja.append(&p);
            }
            None => {
                let texto = texto_completo(&v);
                let tv = gtk::TextView::new();
                tv.set_editable(false);
                tv.set_monospace(true);
                tv.set_wrap_mode(gtk::WrapMode::WordChar);
                tv.buffer().set_text(&texto);
                let s = gtk::ScrolledWindow::new();
                s.set_child(Some(&tv));
                s.set_min_content_width(460);
                s.set_min_content_height(220);
                caja.append(&s);
                let copiar = widgets::boton("Copiar", Some("edit-copy-symbolic"), "cristal");
                let t2 = texto.clone();
                copiar.connect_clicked(move |b| widgets::copiar(b, &t2));
                copiar.set_halign(gtk::Align::End);
                caja.append(&copiar);
            }
        }
        let p = gtk::Popover::new();
        p.set_child(Some(&caja));
        p.set_parent(ancla);
        p.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
        p.popup();
    }

    fn menu_celda(self: &Rc<Self>, ancla: &gtk::Inscription, fila: usize, j: usize, x: f64, y: f64) {
        let yo = Rc::downgrade(self);
        let mut acciones: Vec<(String, &'static str, Rc<dyn Fn()>)> = Vec::new();
        let a = |f: Box<dyn Fn(&Rc<Cuadricula>)>| -> Rc<dyn Fn()> {
            let yo = yo.clone();
            Rc::new(move || {
                if let Some(c) = yo.upgrade() {
                    f(&c);
                }
            })
        };
        let ancla2 = ancla.clone();
        acciones.push(("Ver el valor".into(), "view-reveal-symbolic", a(Box::new(move |c| c.ver_valor(ancla2.upcast_ref())))));
        acciones.push(("Copiar el valor".into(), "edit-copy-symbolic", a(Box::new(|c| c.copiar_celda()))));
        acciones.push(("Copiar las filas como TSV".into(), "edit-copy-symbolic", a(Box::new(|c| c.copiar_como("tsv")))));
        if let Some(v) = self.valor_celda(fila, j) {
            let texto = v.mostrar();
            acciones.push((
                format!("Filtrar por «{}»", formato::recortar(&texto, 24)),
                "edit-find-symbolic",
                a(Box::new(move |c| c.filtro.set_text(&texto))),
            ));
        }
        if self.editable() {
            let ancla3 = ancla.clone();
            acciones.push(("-".into(), "", Rc::new(|| {})));
            acciones.push(("Editar la celda".into(), "document-edit-symbolic", a(Box::new(move |c| c.editar_celda(&ancla3, fila, j)))));
            acciones.push(("Poner NULL (Ctrl+0)".into(), "edit-clear-symbolic", a(Box::new(move |c| c.poner_valor(fila, j, Valor::Nulo)))));
            acciones.push(("!Borrar las filas elegidas (Supr)".into(), "user-trash-symbolic", a(Box::new(|c| c.marcar_borradas()))));
        }
        widgets::menu_en(ancla, x, y, acciones);
    }

    // ───────────── Edición ─────────────

    pub fn poner_edicion(&self, e: Option<Edicion>) {
        *self.edicion.borrow_mut() = e;
    }

    pub fn editable(&self) -> bool {
        self.edicion.borrow().is_some()
    }

    fn avisar_edicion(&self) {
        self.modelo.refrescar_todo();
        if let Some(f) = self.al_editar.borrow().clone() {
            f();
        }
    }

    fn poner_valor(&self, fila: usize, j: usize, v: Valor) {
        let Some(original) = self.datos.borrow().indice_original(fila) else { return };
        let igual = self.datos.borrow().fila(fila).and_then(|f| f.get(j)).is_some_and(|o| *o == v);
        {
            let mut c = self.cambios.borrow_mut();
            if igual && !c.nuevas.contains(&original) {
                if let Some(m) = c.modificadas.get_mut(&original) {
                    m.remove(&j);
                    if m.is_empty() {
                        c.modificadas.remove(&original);
                    }
                }
            } else {
                c.modificadas.entry(original).or_default().insert(j, v);
            }
        }
        self.avisar_edicion();
    }

    fn editar_celda(self: &Rc<Self>, ancla: &gtk::Inscription, fila: usize, j: usize) {
        let Some(v) = self.valor_celda(fila, j) else { return };
        let Some(col) = self.datos.borrow().columnas.get(j).cloned() else { return };
        let caja = widgets::vbox(8);
        caja.append(&widgets::etiqueta(&format!("{} · {}", col.nombre, col.tipo_servidor), &["dim", "pequeno"]));
        let e = gtk::Entry::new();
        // El texto que se edita debe volver al mismo valor si no se toca
        // (un binario, entero en 0x…; no el volcado legible de «Ver valor»).
        let inicial = if v.es_nulo() { String::new() } else { texto_edicion(&v) };
        e.set_text(&inicial);
        e.set_width_chars(36);
        if v.es_nulo() {
            e.set_placeholder_text(Some("NULL"));
        }
        caja.append(&e);
        let error = widgets::etiqueta("", &["error-texto", "pequeno"]);
        caja.append(&error);
        let botones = widgets::hbox(6);
        let nulo = widgets::boton("NULL", None, "cristal");
        let ok = widgets::boton("Aceptar", None, "principal");
        botones.append(&widgets::relleno());
        botones.append(&nulo);
        botones.append(&ok);
        caja.append(&botones);
        let recortado = matches!(v, Valor::Recortado(_));
        if recortado {
            error.set_text("El valor está recortado: ábralo entero con «Ver valor» antes de cambiarlo");
            e.set_sensitive(false);
            ok.set_sensitive(false);
        }
        let zona = match &v {
            Valor::FechaHoraZona(t) => Some(*t.offset()),
            _ => None,
        };
        let p = gtk::Popover::new();
        p.set_child(Some(&caja));
        p.set_parent(ancla);
        p.connect_closed(|p| {
            let p = p.clone();
            glib::idle_add_local_once(move || p.unparent());
        });
        let yo = Rc::downgrade(self);
        let aceptar = {
            let (p, e, error, yo) = (p.clone(), e.clone(), error.clone(), yo.clone());
            let tipo = col.tipo;
            Rc::new(move || {
                let Some(c) = yo.upgrade() else { return };
                if e.text() == inicial.as_str() {
                    // Sin cambios: no se crea ninguno.
                    p.popdown();
                    return;
                }
                // Sin zona escrita, la de los datos que se veían.
                match Valor::desde_texto_en_zona(&e.text(), tipo, zona) {
                    Ok(v) => {
                        c.poner_valor(fila, j, v);
                        p.popdown();
                    }
                    Err(m) => error.set_text(&m),
                }
            })
        };
        let a2 = aceptar.clone();
        e.connect_activate(move |_| a2());
        ok.connect_clicked(move |_| aceptar());
        {
            let (p, yo) = (p.clone(), yo.clone());
            nulo.connect_clicked(move |_| {
                if let Some(c) = yo.upgrade() {
                    c.poner_valor(fila, j, Valor::Nulo);
                }
                p.popdown();
            });
        }
        p.popup();
        e.grab_focus();
    }

    /// Añade una fila nueva vacía al final.
    pub fn anadir_fila_nueva(&self) {
        let ncols = self.datos.borrow().columnas.len();
        if ncols == 0 || !self.editable() {
            return;
        }
        let original = self.datos.borrow().total();
        self.datos.borrow_mut().anadir(vec![vec![Valor::Nulo; ncols].into_boxed_slice()]);
        self.cambios.borrow_mut().nuevas.insert(original);
        let n = self.datos.borrow().len();
        self.modelo.poner(n);
        self.vista.scroll_to((n - 1) as u32, None::<&gtk::ColumnViewColumn>, gtk::ListScrollFlags::FOCUS, None);
        self.avisar_edicion();
    }

    /// Marca (o desmarca) para borrar las filas elegidas.
    pub fn marcar_borradas(&self) {
        let sel = self.seleccion.selection();
        if sel.size() == 0 {
            self.info.set_text("Elija antes las filas que quiere borrar");
            return;
        }
        let elegidas = self.filas_elegidas();
        {
            let d = self.datos.borrow();
            let mut c = self.cambios.borrow_mut();
            for i in elegidas {
                if let Some(o) = d.indice_original(i)
                    && !c.borradas.remove(&o)
                {
                    c.borradas.insert(o);
                }
            }
        }
        self.avisar_edicion();
    }

    /// Deshace los cambios pendientes (las filas nuevas desaparecen al recargar).
    pub fn deshacer_cambios(&self) {
        *self.cambios.borrow_mut() = Cambios::default();
        self.avisar_edicion();
    }

    /// Lote de cambios para el motor.
    pub fn lote(&self) -> Result<LoteCambios, String> {
        let e = self.edicion.borrow().clone().ok_or("Este resultado no se puede editar")?;
        let datos = self.datos.borrow();
        let cambios = self.cambios.borrow();
        let columnas = datos.columnas.clone();
        let indice = |n: &str| columnas.iter().position(|c| c.nombre == n);
        let claves: Vec<usize> = e
            .clave
            .iter()
            .map(|k| indice(k).ok_or_else(|| format!("La columna «{k}» de la clave no está en el resultado")))
            .collect::<Result<_, _>>()?;
        // Fila original por índice: se recorren las visibles.
        let mut por_original: BTreeMap<usize, &Fila> = BTreeMap::new();
        for i in 0..datos.len() {
            if let (Some(o), Some(f)) = (datos.indice_original(i), datos.fila(i)) {
                por_original.insert(o, f);
            }
        }
        let clave_de = |f: &Fila| -> Vec<(String, Valor)> {
            claves.iter().map(|&k| (columnas[k].nombre.clone(), f.get(k).cloned().unwrap_or(Valor::Nulo))).collect()
        };
        let mut lista = Vec::new();
        for o in &cambios.borradas {
            if cambios.nuevas.contains(o) {
                continue;
            }
            if let Some(f) = por_original.get(o) {
                lista.push(CambioFila::Borrar { clave: clave_de(f) });
            }
        }
        for (o, m) in &cambios.modificadas {
            if cambios.nuevas.contains(o) || cambios.borradas.contains(o) {
                continue;
            }
            let Some(f) = por_original.get(o) else { continue };
            let cambios_fila: Vec<(String, Valor)> = m.iter().map(|(j, v)| (columnas[*j].nombre.clone(), v.clone())).collect();
            let originales: Vec<(String, Valor)> =
                m.keys().map(|j| (columnas[*j].nombre.clone(), f.get(*j).cloned().unwrap_or(Valor::Nulo))).collect();
            lista.push(CambioFila::Actualizar { clave: clave_de(f), cambios: cambios_fila, originales });
        }
        for o in &cambios.nuevas {
            if cambios.borradas.contains(o) {
                continue;
            }
            let valores: Vec<(String, Valor)> = cambios
                .modificadas
                .get(o)
                .map(|m| m.iter().map(|(j, v)| (columnas[*j].nombre.clone(), v.clone())).collect())
                .unwrap_or_default();
            if valores.is_empty() {
                continue;
            }
            lista.push(CambioFila::Insertar { valores });
        }
        if lista.is_empty() {
            return Err("No hay cambios que guardar".into());
        }
        Ok(LoteCambios { tabla: e.tabla, clave: e.clave, cambios: lista, comprobar_originales: true, devolver_filas: false })
    }

    /// Valores numéricos de una columna (para los gráficos).
    pub fn datos_compartidos(&self) -> Rc<RefCell<TablaResultados>> {
        self.datos.clone()
    }
}

/// Escritor en memoria compartido (para copiar al portapapeles).
#[derive(Clone, Default)]
struct Bufer(Arc<Mutex<Vec<u8>>>);

impl Write for Bufer {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().map_err(|_| std::io::Error::other("bloqueo"))?.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Texto de una línea y clase CSS de una celda.
pub fn texto_celda(v: &Valor) -> (String, &'static str) {
    let clase = match v {
        Valor::Nulo => return ("NULL".into(), "nulo"),
        Valor::Entero(_) | Valor::EnteroSinSigno(_) | Valor::Real(_) | Valor::Decimal(_) => "numero",
        Valor::Booleano(_) => "booleano",
        Valor::Json(_) | Valor::Lista(_) => "json",
        Valor::Fecha(_) | Valor::Hora(_) | Valor::FechaHora(_) | Valor::FechaHoraZona(_) => "fecha",
        Valor::Binario(_) => "binario",
        _ => "texto",
    };
    let mut t = match v {
        Valor::Booleano(b) => if *b { "✓ sí" } else { "✗ no" }.to_string(),
        otro => otro.mostrar(),
    };
    if t.len() > 400 {
        let mut corte = 400;
        while !t.is_char_boundary(corte) {
            corte -= 1;
        }
        t.truncate(corte);
        t.push('…');
    }
    if t.contains(['\n', '\r', '\t']) {
        t = t.replace("\r\n", "⏎").replace(['\n', '\r'], "⏎").replace('\t', " ");
    }
    (t, clase)
}

/// Texto para editar un valor en la celda: el que [`Valor::desde_texto`]
/// convierte de vuelta al mismo valor.
pub fn texto_edicion(v: &Valor) -> String {
    match v {
        Valor::Json(j) => j.to_string(),
        otro => otro.texto_editable(),
    }
}

/// Texto completo de un valor (JSON formateado, binario en hexadecimal).
pub fn texto_completo(v: &Valor) -> String {
    match v {
        Valor::Json(j) => serde_json::to_string_pretty(&**j).unwrap_or_else(|_| j.to_string()),
        Valor::Binario(b) => {
            let mut s = String::new();
            for (i, trozo) in b.chunks(16).take(256).enumerate() {
                s.push_str(&format!("{:08x}  ", i * 16));
                for x in trozo {
                    s.push_str(&format!("{x:02x} "));
                }
                s.push('\n');
            }
            if b.len() > 4096 {
                s.push_str(&format!("… ({})\n", formato::tamano(b.len() as u64)));
            }
            s
        }
        Valor::Recortado(r) => format!("{}…\n\n(valor recortado: {} en total)", r.inicio, formato::tamano(r.bytes)),
        otro => otro.mostrar(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn textos_de_celda() {
        assert_eq!(texto_celda(&Valor::Nulo), ("NULL".to_string(), "nulo"));
        assert_eq!(texto_celda(&Valor::Entero(5)).1, "numero");
        assert_eq!(texto_celda(&Valor::Texto("a\nb".into())).0, "a⏎b");
        assert_eq!(texto_celda(&Valor::Booleano(true)).0, "✓ sí");
        let largo = "x".repeat(1000);
        assert!(texto_celda(&Valor::Texto(largo)).0.chars().count() <= 401);
    }

    #[test]
    fn resumen_de_cambios() {
        let mut c = Cambios::default();
        assert!(c.vacio());
        c.modificadas.entry(1).or_default().insert(0, Valor::Entero(1));
        c.nuevas.insert(5);
        c.borradas.insert(2);
        assert_eq!(c.resumen(), "1 fila modificada, 1 fila nueva, 1 fila borrada");
        assert_eq!(c.filas(), 3);
    }

    #[test]
    fn json_formateado() {
        let v = Valor::json(serde_json::json!({"a": 1}));
        assert!(texto_completo(&v).contains("\n"));
    }
}
