//! Estado de la aplicación y ventana principal: barra de título de cristal,
//! navegador lateral, pestañas de trabajo, barra de estado, conexiones
//! abiertas y preguntas del motor.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use dbcontroler_motor::ejecucion::Cupo;
use dbcontroler_motor::fachada::{ConfigServicio, EventoServicio, IdConexion, Pendiente, Pregunta, Servicio};
use dbcontroler_motor::introspeccion::{Ambito, InfoServidor, RefObjeto};
use dbcontroler_motor::perfil::{Entorno, PerfilConexion};
use dbcontroler_motor::rutas::Rutas;
use dbcontroler_motor::secretos::{Llavero, LlaveroMemoria, LlaveroSistema, Secreto};
use dbcontroler_motor::sql::Catalogo;
use dbcontroler_motor::{Dialecto, Motor};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;
use uuid::Uuid;

use crate::acciones;
use crate::preferencias::{Preferencias, TemaEfectivo};
use crate::widgets::{self, Avisos, TipoAviso};

/// Identificador de la aplicación (también el del icono y el `.desktop`).
pub const APP_ID: &str = "es.rafaelsalas.dbcontroler";

/// Cómo se arranca.
#[derive(Debug, Clone, Default)]
pub struct Arranque {
    /// Llavero en memoria y sin tocar la sesión del usuario.
    pub aislado: bool,
    /// Captura de pantalla: (archivo PNG, pantalla).
    pub captura: Option<(PathBuf, String)>,
}

/// Conexión abierta vista desde la interfaz.
pub struct ConexionUi {
    pub id: IdConexion,
    pub perfil: PerfilConexion,
    pub info: RefCell<InfoServidor>,
    /// Catálogo para el asistente de la base de la conexión (vacío
    /// mientras carga).
    pub catalogo: RefCell<Arc<Catalogo>>,
    /// Catálogos de otras bases (las de las pestañas que trabajan en otra
    /// base), por nombre de base.
    pub otros_catalogos: RefCell<HashMap<String, Arc<Catalogo>>>,
    /// Bases de la conexión para el selector de las pestañas (se piden una
    /// vez; `None` = aún no).
    pub bases: RefCell<Option<Vec<String>>>,
    /// Hay una transacción abierta en la sesión de trabajo.
    pub transaccion: Cell<bool>,
    /// Cupos de ejecuciones que esperan a que se pidan más filas: se
    /// cierran antes de ejecutar otra cosa en la misma sesión.
    pub esperas: RefCell<Vec<Cupo>>,
}

impl ConexionUi {
    pub fn dialecto(&self) -> Dialecto {
        self.motor().dialecto()
    }

    /// El motor que se ha encontrado al conectar, no el del perfil: un perfil
    /// de MariaDB que apunta a un MySQL (o al revés) se trata como lo que es.
    pub fn motor(&self) -> Motor {
        self.info.borrow().motor
    }

    pub fn catalogo(&self) -> Arc<Catalogo> {
        self.catalogo.borrow().clone()
    }

    /// Base de la conexión (la que tienen las pestañas nuevas): la base en
    /// SQL Server y PostgreSQL, la base actual (`esquema_actual`) en MySQL y
    /// MariaDB, ninguna en SQLite.
    pub fn base_trabajo(&self) -> Option<String> {
        self.info.borrow().base_de_trabajo()
    }

    /// Base en la que se trabaja con un objeto del árbol (ver
    /// [`RefObjeto::base_de_trabajo`]); sin base conocida, la de la conexión.
    pub fn base_de(&self, o: &RefObjeto) -> Option<String> {
        o.base_de_trabajo(self.motor()).or_else(|| self.base_trabajo())
    }

    /// Un objeto con su base: los que no la traen (los del catálogo, los de
    /// un diagrama) son de la base del catálogo de la que salen, y se
    /// resuelven en ella aunque la sesión esté en otra.
    pub fn con_base(&self, mut o: RefObjeto, base: Option<&str>) -> RefObjeto {
        if o.base.is_none() && matches!(self.motor(), Motor::SqlServer | Motor::Postgres) {
            o.base = base.map(str::to_string).or_else(|| self.base_trabajo());
        }
        o
    }

    /// Base en la que se trabaja con una tabla (la de la referencia; en
    /// MySQL y MariaDB, su esquema).
    pub fn base_de_tabla(&self, t: &dbcontroler_motor::sql::RefTabla) -> Option<String> {
        self.base_de(&RefObjeto { base: t.base.clone(), esquema: t.esquema.clone(), nombre: t.nombre.clone(), tipo: dbcontroler_motor::introspeccion::TipoObjeto::Tabla })
    }

    /// ¿Es `base` la de la conexión?
    pub fn es_base_de_la_conexion(&self, base: Option<&str>) -> bool {
        match (base, self.base_trabajo()) {
            (None, _) | (_, None) => true,
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(&b),
        }
    }

    /// Catálogo de una base: el de la conexión o el de otra base ya leído
    /// (vacío si aún no se ha pedido: ver [`App::cargar_catalogo_de`]).
    pub fn catalogo_de(&self, base: Option<&str>) -> Arc<Catalogo> {
        match base {
            Some(b) if !self.es_base_de_la_conexion(Some(b)) => {
                if let Some(c) = self.otros_catalogos.borrow().get(b).filter(|c| !c.tablas.is_empty()) {
                    return c.clone();
                }
                // MySQL y MariaDB: el del servidor visto desde esa base.
                if matches!(self.motor(), Motor::MySql | Motor::MariaDb) {
                    let todo = self.catalogo();
                    if !todo.tablas.is_empty() {
                        let c = self.ajustar_catalogo(todo, Some(b));
                        self.otros_catalogos.borrow_mut().insert(b.to_string(), c.clone());
                        return c;
                    }
                }
                self.otros_catalogos.borrow().get(b).cloned().unwrap_or_else(|| Arc::new(Catalogo::vacio(self.dialecto())))
            }
            _ => self.catalogo(),
        }
    }

    /// Ámbito del catálogo del asistente.
    pub fn ambito_catalogo(&self) -> Ambito {
        self.ambito_de(self.base_trabajo().as_deref())
    }

    /// Ámbito del catálogo de una base. En MySQL y MariaDB, el de todo el
    /// servidor (un nombre `otra.tabla` es habitual y se valida y completa
    /// con él), del que [`ConexionUi::ajustar_catalogo`] hace el de cada base.
    pub fn ambito_de(&self, base: Option<&str>) -> Ambito {
        match (self.motor(), base) {
            (Motor::Sqlite | Motor::MySql | Motor::MariaDb, _) | (_, None) => Ambito::Servidor,
            (Motor::Postgres | Motor::SqlServer, Some(b)) => Ambito::Base(b.to_string()),
        }
    }

    /// El catálogo de todo el servidor de MySQL y MariaDB, visto desde una
    /// base: es la de por defecto (los nombres sin calificar son suyos) y
    /// la única de la ruta de búsqueda. En los demás motores, tal cual.
    pub fn ajustar_catalogo(&self, cat: Arc<Catalogo>, base: Option<&str>) -> Arc<Catalogo> {
        match (self.motor(), base) {
            (Motor::MySql | Motor::MariaDb, Some(b)) if cat.esquema_por_defecto.as_deref() != Some(b) || cat.base.as_deref() != Some(b) => {
                let mut c = (*cat).clone();
                c.base = Some(b.to_string());
                c.esquema_por_defecto = Some(b.to_string());
                c.ruta_busqueda = vec![b.to_string()];
                Arc::new(c)
            }
            _ => cat,
        }
    }

    /// «Tienda · ventas»: la conexión con una base (la de la conexión si
    /// no se da).
    pub fn descripcion_en(&self, base: Option<&str>) -> String {
        let base = match (base.map(str::to_string).or_else(|| self.base_trabajo()), self.motor()) {
            (_, Motor::Sqlite) | (None, _) => String::new(),
            (Some(b), _) => format!(" · {b}"),
        };
        crate::formato::recortar(&format!("{}{base}", self.perfil.nombre), 48)
    }

    /// Cierra los cursores que esperaban a que se pidieran más filas.
    pub fn cerrar_esperas(&self) {
        for c in self.esperas.borrow_mut().drain(..) {
            c.cerrar();
        }
    }

    /// Texto corto: «Tienda · ventas» (la conexión y su base; en SQLite,
    /// donde la «base» es la ruta del archivo, solo el nombre).
    pub fn descripcion(&self) -> String {
        self.descripcion_en(None)
    }
}

/// Una pestaña del área de trabajo.
pub trait Pestana: Any {
    fn raiz(&self) -> gtk::Widget;
    fn titulo(&self) -> String;
    fn icono(&self) -> &'static str;
    fn conexion(&self) -> Option<IdConexion> {
        None
    }
    /// Base en la que trabaja la pestaña (ver [`ConexionUi::base_trabajo`]);
    /// `None` = la de la conexión.
    fn base(&self) -> Option<String> {
        None
    }
    /// Atiende una acción de la ventana; `true` si la ha hecho.
    fn accion(&self, _nombre: &str) -> bool {
        false
    }
    fn al_activar(&self) {}
    /// ¿Se puede cerrar sin preguntar?
    fn puede_cerrar(&self) -> bool {
        true
    }
    fn al_cerrar(&self) {}
    fn como_any(&self) -> &dyn Any;
}

/// Saltos con nombre (capturas y pruebas).
#[derive(Default)]
pub struct Ganchos {
    pub acciones: RefCell<HashMap<String, Rc<dyn Fn()>>>,
}

/// Barra de estado.
pub struct BarraEstado {
    pub raiz: gtk::Box,
    conexion: gtk::Label,
    motor: gtk::Box,
    transaccion: gtk::Box,
    filas: gtk::Label,
    tiempo: gtk::Label,
    posicion: gtk::Label,
}

impl BarraEstado {
    fn new() -> BarraEstado {
        let raiz = widgets::hbox(12);
        raiz.add_css_class("barra-estado");
        let motor = widgets::hbox(6);
        let conexion = widgets::etiqueta("Sin conexión", &[]);
        conexion.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        conexion.set_max_width_chars(90);
        raiz.append(&motor);
        raiz.append(&conexion);
        let transaccion = widgets::hbox(6);
        transaccion.set_visible(false);
        raiz.append(&transaccion);
        raiz.append(&widgets::relleno());
        let filas = widgets::etiqueta("", &["numero"]);
        let tiempo = widgets::etiqueta("", &["numero"]);
        let posicion = widgets::etiqueta("", &["numero", "tenue"]);
        raiz.append(&filas);
        raiz.append(&tiempo);
        raiz.append(&posicion);
        BarraEstado { raiz, conexion, motor, transaccion, filas, tiempo, posicion }
    }

    pub fn poner_resultado(&self, filas: &str, tiempo: &str) {
        self.filas.set_text(filas);
        self.tiempo.set_text(tiempo);
    }

    pub fn poner_posicion(&self, texto: &str) {
        self.posicion.set_text(texto);
    }
}

/// Estado compartido de la aplicación.
pub struct App {
    pub servicio: Arc<Servicio>,
    pub ventana: gtk::ApplicationWindow,
    pub prefs: RefCell<Preferencias>,
    pub avisos: Avisos,
    pub arranque: Arranque,
    pub perfiles: RefCell<Vec<PerfilConexion>>,
    pub conexiones: RefCell<BTreeMap<IdConexion, Rc<ConexionUi>>>,
    abriendo: RefCell<HashMap<Uuid, Vec<Box<dyn FnOnce(Rc<ConexionUi>)>>>>,
    pub cuaderno: gtk::Notebook,
    pub pila: gtk::Stack,
    pestanas: RefCell<Vec<Rc<dyn Pestana>>>,
    pub navegador: RefCell<Option<Rc<crate::navegador::Navegador>>>,
    pub inicio: RefCell<Option<Rc<crate::pantallas::inicio::Inicio>>>,
    lateral: gtk::Revealer,
    chip_conexion: gtk::Box,
    pub estado: BarraEstado,
    pub ganchos: Ganchos,
    tema: Cell<TemaEfectivo>,
    /// Pestaña activa antes del cambio (para volver al cerrar).
    ultima: Cell<Option<u32>>,
}

impl App {
    /// Crea el servicio, la ventana y las pantallas.
    pub fn construir(aplicacion: &gtk::Application, arranque: Arranque) -> anyhow::Result<Rc<App>> {
        let rutas = Rutas::desde_entorno()?;
        let (prefs, aviso_prefs) = Preferencias::cargar(&Preferencias::ruta(&rutas.config));
        let llavero: Arc<dyn Llavero> = if arranque.aislado { Arc::new(LlaveroMemoria::new()) } else { Arc::new(LlaveroSistema) };
        let (servicio, eventos) = Servicio::iniciar(ConfigServicio {
            rutas: rutas.clone(),
            llavero: llavero.clone(),
            hilos: 0,
            capacidad_eventos: 32,
            maximo_historial: 5000,
        })?;
        let servicio = Arc::new(servicio);
        if arranque.aislado {
            sembrar_claves(&servicio, llavero);
        }
        let aviso_estilo = crate::estilo::cargar(&rutas.config, &prefs);

        let ventana = gtk::ApplicationWindow::builder()
            .application(aplicacion)
            .title("DBcontroler")
            .default_width(1440)
            .default_height(880)
            .width_request(900)
            .height_request(600)
            .build();
        ventana.add_css_class("dbcontroler");
        let tema = crate::estilo::tema_efectivo(prefs.tema);
        crate::estilo::tema_en(&ventana, tema);

        let cuaderno = gtk::Notebook::new();
        cuaderno.set_scrollable(true);
        cuaderno.set_show_border(false);
        cuaderno.set_hexpand(true);
        cuaderno.set_vexpand(true);
        let pila = gtk::Stack::new();
        pila.set_transition_type(gtk::StackTransitionType::Crossfade);
        pila.set_transition_duration(200);
        let lateral = gtk::Revealer::new();
        lateral.set_transition_type(gtk::RevealerTransitionType::SlideRight);
        lateral.set_reveal_child(prefs.navegador_visible);
        // Oculto del todo (no solo plegado) para que el separador no ocupe.
        lateral.set_visible(prefs.navegador_visible);

        let app = Rc::new(App {
            servicio,
            ventana,
            prefs: RefCell::new(prefs),
            avisos: Avisos::new(),
            arranque,
            perfiles: RefCell::new(Vec::new()),
            conexiones: RefCell::new(BTreeMap::new()),
            abriendo: RefCell::new(HashMap::new()),
            cuaderno,
            pila,
            pestanas: RefCell::new(Vec::new()),
            navegador: RefCell::new(None),
            inicio: RefCell::new(None),
            lateral,
            chip_conexion: widgets::hbox(6),
            estado: BarraEstado::new(),
            ganchos: Ganchos::default(),
            tema: Cell::new(tema),
            ultima: Cell::new(None),
        });
        app.montar_ventana();
        app.registrar_acciones();
        app.escuchar_eventos(eventos);
        for aviso in [aviso_prefs, aviso_estilo].into_iter().flatten() {
            app.avisos.mostrar(&aviso, TipoAviso::Error);
        }
        {
            let a = Rc::downgrade(&app);
            crate::estilo::al_cambiar_sistema(move || {
                if let Some(a) = a.upgrade() {
                    a.aplicar_tema();
                }
            });
        }
        app.recargar_perfiles();
        app.mostrar_inicio();
        if !app.arranque.aislado {
            crate::pantallas::editor::restaurar_sesion(&app);
        }
        Ok(app)
    }

    fn montar_ventana(self: &Rc<Self>) {
        // Barra de título propia.
        let barra = gtk::WindowHandle::new();
        let centro = gtk::CenterBox::new();
        centro.add_css_class("barra-titulo");
        let marca = widgets::hbox(10);
        marca.append(&crate::iconos::logotipo(26));
        let textos = widgets::vbox(0);
        textos.set_valign(gtk::Align::Center);
        textos.append(&widgets::etiqueta("DBcontroler", &["marca"]));
        textos.append(&widgets::etiqueta("bases de datos a la vista", &["marca-sub"]));
        marca.append(&textos);
        self.chip_conexion.add_css_class("conexion-activa");
        self.chip_conexion.set_valign(gtk::Align::Center);
        self.chip_conexion.set_margin_start(14);
        self.chip_conexion.set_visible(false);
        marca.append(&self.chip_conexion);
        centro.set_start_widget(Some(&marca));

        let buscar = gtk::Button::new();
        buscar.add_css_class("busqueda-global");
        let contenido = widgets::hbox(8);
        contenido.append(&widgets::icono("system-search-symbolic", 14));
        let t = widgets::etiqueta("Buscar tablas, scripts, historial…", &[]);
        t.set_ellipsize(gtk::pango::EllipsizeMode::End);
        t.set_hexpand(true);
        contenido.append(&t);
        contenido.append(&widgets::etiqueta(&acciones::legible("<Control>k"), &["atajo"]));
        buscar.set_child(Some(&contenido));
        buscar.set_valign(gtk::Align::Center);
        buscar.set_action_name(Some("win.buscar"));
        centro.set_center_widget(Some(&buscar));

        let fin = widgets::hbox(6);
        for (icono, texto, accion) in [
            ("go-home-symbolic", "Inicio", "win.inicio"),
            ("list-add-symbolic", "Consulta nueva (Ctrl+T)", "win.nueva-consulta"),
            ("sidebar-show-symbolic", "Mostrar u ocultar el navegador (Ctrl+B)", "win.navegador"),
            ("emblem-system-symbolic", "Ajustes", "win.ajustes"),
        ] {
            let b = widgets::boton_icono(icono, texto);
            b.set_action_name(Some(accion));
            fin.append(&b);
        }
        let controles = gtk::WindowControls::new(gtk::PackType::End);
        controles.set_decoration_layout(Some(":minimize,maximize,close"));
        controles.set_margin_start(6);
        controles.set_valign(gtk::Align::Center);
        fin.append(&controles);
        centro.set_end_widget(Some(&fin));
        barra.set_child(Some(&centro));
        self.ventana.set_titlebar(Some(&barra));

        // Navegador lateral.
        let nav = crate::navegador::Navegador::new(self);
        nav.raiz.add_css_class("lateral");
        nav.raiz.add_css_class("navegador");
        self.lateral.set_child(Some(&nav.raiz));
        *self.navegador.borrow_mut() = Some(nav);

        // Área de trabajo: inicio o pestañas.
        let inicio = crate::pantallas::inicio::Inicio::new(self);
        self.pila.add_named(&inicio.raiz, Some("inicio"));
        *self.inicio.borrow_mut() = Some(inicio);
        let trabajo = widgets::vbox(0);
        trabajo.add_css_class("panel");
        trabajo.append(&self.cuaderno);
        self.pila.add_named(&trabajo, Some("trabajo"));
        self.pila.add_css_class("area-trabajo");
        // Las páginas ocultas no deben fijar la anchura mínima de la ventana.
        self.pila.set_hhomogeneous(false);
        self.pila.set_hexpand(true);
        self.pila.set_vexpand(true);

        // Navegador y área de trabajo con un borde arrastrable entre los dos;
        // al cambiar el tamaño de la ventana, el espacio es del área de
        // trabajo. La anchura se recuerda.
        let cuerpo = gtk::Paned::new(gtk::Orientation::Horizontal);
        cuerpo.add_css_class("cuerpo");
        self.lateral.set_hexpand(false);
        cuerpo.set_start_child(Some(&self.lateral));
        cuerpo.set_end_child(Some(&self.pila));
        cuerpo.set_resize_start_child(false);
        cuerpo.set_shrink_start_child(false);
        cuerpo.set_shrink_end_child(false);
        cuerpo.set_vexpand(true);
        cuerpo.set_position(self.prefs.borrow().ancho_navegador);
        {
            let app = Rc::downgrade(self);
            let espera: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
            cuerpo.connect_position_notify(move |c| {
                let Some(app) = app.upgrade() else { return };
                if !app.lateral.is_visible() {
                    return;
                }
                // Se guarda al parar de arrastrar, no en cada píxel.
                if let Some(id) = espera.borrow_mut().take() {
                    id.remove();
                }
                let (yo, e2, ancho) = (Rc::downgrade(&app), espera.clone(), c.position());
                let id = glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
                    e2.borrow_mut().take();
                    if let Some(app) = yo.upgrade() {
                        app.guardar_ancho_navegador(ancho);
                    }
                });
                *espera.borrow_mut() = Some(id);
            });
        }

        let todo = widgets::vbox(0);
        todo.append(&cuerpo);
        todo.append(&self.estado.raiz);

        let capa = gtk::Overlay::new();
        capa.set_child(Some(&todo));
        capa.add_overlay(&self.avisos.widget);
        self.ventana.set_child(Some(&capa));
        self.ventana.set_icon_name(Some(APP_ID));

        {
            let app = Rc::downgrade(self);
            self.cuaderno.connect_switch_page(move |_, _, n| {
                if let Some(app) = app.upgrade() {
                    let a = app.clone();
                    // Tras el cambio (el cuaderno todavía no ha actualizado la página actual).
                    glib::idle_add_local_once(move || a.al_cambiar_pestana());
                    app.ultima.set(Some(n));
                }
            });
        }
        {
            let app = Rc::downgrade(self);
            self.cuaderno.connect_page_removed(move |c, _, _| {
                if let Some(app) = app.upgrade()
                    && c.n_pages() == 0
                {
                    app.mostrar_inicio();
                }
            });
        }

        // Al cerrar: transacciones abiertas y pestañas sin guardar.
        let app = Rc::downgrade(self);
        self.ventana.connect_close_request(move |_| {
            let Some(app) = app.upgrade() else { return glib::Propagation::Proceed };
            let abiertas: Vec<Rc<ConexionUi>> = app.conexiones.borrow().values().filter(|c| c.transaccion.get()).cloned().collect();
            if abiertas.is_empty() {
                app.al_salir();
                return glib::Propagation::Proceed;
            }
            let nombres = abiertas.iter().map(|c| format!("«{}»", c.perfil.nombre)).collect::<Vec<_>>().join(", ");
            let cuerpo = widgets::parrafo(
                &format!("Hay transacciones abiertas en {nombres}. ¿Qué hacemos con los cambios que no se han confirmado?"),
                &[],
            );
            cuerpo.set_max_width_chars(56);
            let app2 = app.clone();
            widgets::dialogo(
                app.ventana.upcast_ref(),
                "Transacciones abiertas",
                &cuerpo,
                &[("Cancelar", "cristal"), ("Deshacer y salir", "peligro"), ("Confirmar y salir", "principal")],
                move |r, _| {
                    match r {
                        Some(1) | Some(2) => {
                            let confirmar = r == Some(2);
                            let app3 = app2.clone();
                            let abiertas = abiertas.clone();
                            glib::spawn_future_local(async move {
                                for c in abiertas {
                                    let p = if confirmar { app3.servicio.confirmar(c.id) } else { app3.servicio.deshacer(c.id) };
                                    if let Err(e) = p.await {
                                        app3.avisos.mostrar(&format!("«{}»: {e}", c.perfil.nombre), TipoAviso::Error);
                                    }
                                    c.transaccion.set(false);
                                }
                                app3.al_salir();
                                app3.ventana.destroy();
                            });
                        }
                        _ => {}
                    }
                    true
                },
            );
            glib::Propagation::Stop
        });
    }

    fn al_salir(&self) {
        if !self.arranque.aislado {
            crate::pantallas::editor::guardar_sesion(self);
        }
        for p in self.pestanas.borrow().iter() {
            p.al_cerrar();
        }
    }

    // ──────────────────────────── Acciones ────────────────────────────

    fn registrar_acciones(self: &Rc<Self>) {
        for (nombre, _, _) in acciones::ACCIONES {
            let a = gtk::gio::SimpleAction::new(nombre, None);
            let app = Rc::downgrade(self);
            let n = nombre.to_string();
            a.connect_activate(move |_, _| {
                if let Some(app) = app.upgrade() {
                    app.despachar(&n);
                }
            });
            self.ventana.add_action(&a);
        }
        self.aplicar_atajos();
    }

    /// Aplica los atajos (los de serie o los cambiados en Ajustes).
    pub fn aplicar_atajos(&self) {
        let Some(aplicacion) = self.ventana.application() else { return };
        let prefs = self.prefs.borrow();
        for (nombre, _, _) in acciones::ACCIONES {
            let a = acciones::atajo(&prefs.atajos, nombre);
            let lista: Vec<&str> = if a.is_empty() || !acciones::valido(&a) { vec![] } else { vec![a.as_str()] };
            aplicacion.set_accels_for_action(&format!("win.{nombre}"), &lista);
        }
    }

    /// Ejecuta una acción de la ventana: primero la pestaña activa, después
    /// las globales.
    pub fn despachar(self: &Rc<Self>, nombre: &str) {
        if let Some(p) = self.pestana_activa()
            && p.accion(nombre)
        {
            return;
        }
        match nombre {
            "nueva-conexion" => crate::pantallas::conexion::abrir(self, None),
            "nueva-consulta" => {
                // En la conexión y la base de la pestaña activa.
                let c = self.conexion_activa();
                let base = c.as_ref().and_then(|_| self.base_activa());
                let c = c.or_else(|| self.conexiones.borrow().values().next().cloned());
                crate::pantallas::editor::abrir_en(self, c, base, "");
            }
            "cerrar-pestana" => {
                if let Some(n) = self.cuaderno.current_page() {
                    self.cerrar_pagina(n);
                }
            }
            "buscar" => crate::pantallas::busqueda::abrir(self),
            "navegador" => {
                let v = !self.lateral.reveals_child();
                self.lateral.set_visible(v);
                self.lateral.set_reveal_child(v);
                self.cambiar_prefs(|p| p.navegador_visible = v);
            }
            "refrescar" => {
                if let Some(n) = self.navegador.borrow().clone() {
                    n.refrescar();
                }
            }
            "confirmar" | "deshacer" => self.terminar_transaccion(nombre == "confirmar"),
            "inicio" => self.mostrar_inicio(),
            "ajustes" => crate::pantallas::ajustes::abrir(self),
            "constructor" | "asistente" | "diagrama" | "usuarios" => {
                let activa = self.conexion_activa();
                let base = activa.as_ref().and_then(|_| self.base_activa());
                let Some(c) = activa.or_else(|| self.conexiones.borrow().values().next().cloned()) else {
                    self.avisos.mostrar("Abra antes una conexión", TipoAviso::Info);
                    return;
                };
                match nombre {
                    "constructor" => crate::pantallas::constructor::abrir_en(self, &c, base, None),
                    "asistente" => {
                        crate::pantallas::asistente::abrir_en(self, &c, base);
                    }
                    "usuarios" => crate::pantallas::usuarios::abrir(self, &c),
                    _ => crate::pantallas::diagrama::abrir(self, &c, base, None),
                }
            }
            "historial" => crate::pantallas::historial::abrir(self),
            "ayuda-atajos" => crate::pantallas::ajustes::mostrar_atajos(self),
            _ => {}
        }
    }

    // ──────────────────────────── Tema y preferencias ────────────────────────────

    /// Guarda la anchura del navegador (sin volver a aplicar el estilo).
    fn guardar_ancho_navegador(&self, ancho: i32) {
        let mut p = self.prefs.borrow_mut();
        let ancho = ancho.clamp(crate::preferencias::ANCHO_NAVEGADOR_MIN, crate::preferencias::ANCHO_NAVEGADOR_MAX);
        if p.ancho_navegador == ancho {
            return;
        }
        p.ancho_navegador = ancho;
        if !self.arranque.aislado
            && let Err(e) = p.guardar(&Preferencias::ruta(&self.servicio.rutas().config))
        {
            self.avisos.mostrar(&format!("{e:#}"), TipoAviso::Error);
        }
    }

    /// Cambia las preferencias, las guarda y las aplica.
    pub fn cambiar_prefs(&self, f: impl FnOnce(&mut Preferencias)) {
        {
            let mut p = self.prefs.borrow_mut();
            f(&mut p);
            *p = p.clone().saneada();
            crate::estilo::aplicar(&p);
            if let Err(e) = p.guardar(&Preferencias::ruta(&self.servicio.rutas().config))
                && !self.arranque.aislado
            {
                self.avisos.mostrar(&format!("{e:#}"), TipoAviso::Error);
            }
        }
        self.aplicar_tema();
    }

    /// Vuelve a calcular el tema efectivo (tras cambiarlo o si cambia el del
    /// escritorio con «Sistema»).
    pub fn aplicar_tema(&self) {
        let t = crate::estilo::tema_efectivo(self.prefs.borrow().tema);
        crate::estilo::tema_en(&self.ventana, t);
        // Siempre, también al arrancar: los editores que se creen después
        // toman el esquema del tema real (antes empezaban en el oscuro).
        crate::editor::cambiar_esquema_todos(t);
        if t != self.tema.get() {
            self.tema.set(t);
            for p in self.pestanas.borrow().iter() {
                p.raiz().queue_draw();
            }
        }
    }

    pub fn tema(&self) -> TemaEfectivo {
        self.tema.get()
    }

    // ──────────────────────────── Perfiles y conexiones ────────────────────────────

    /// Vuelve a leer los perfiles y refresca el inicio y el navegador.
    pub fn recargar_perfiles(self: &Rc<Self>) {
        let p = self.servicio.perfiles();
        let app = self.clone();
        glib::spawn_future_local(async move {
            match p.await {
                Ok(lista) => app.poner_perfiles(lista),
                Err(e) => app.avisos.mostrar(&format!("No se pudieron leer las conexiones: {e}"), TipoAviso::Error),
            }
        });
    }

    /// Sustituye la lista de perfiles (tras guardar o borrar uno).
    pub fn poner_perfiles(&self, lista: Vec<PerfilConexion>) {
        *self.perfiles.borrow_mut() = lista;
        if let Some(i) = self.inicio.borrow().clone() {
            i.refrescar();
        }
        if let Some(n) = self.navegador.borrow().clone() {
            n.refrescar_perfiles();
        }
    }

    pub fn perfil(&self, id: Uuid) -> Option<PerfilConexion> {
        self.perfiles.borrow().iter().find(|p| p.id == id).cloned()
    }

    /// Conexión abierta de un perfil.
    pub fn conexion_de(&self, perfil: Uuid) -> Option<Rc<ConexionUi>> {
        self.conexiones.borrow().values().find(|c| c.perfil.id == perfil).cloned()
    }

    pub fn conexion(&self, id: IdConexion) -> Option<Rc<ConexionUi>> {
        self.conexiones.borrow().get(&id).cloned()
    }

    /// Conexión de la pestaña activa.
    pub fn conexion_activa(&self) -> Option<Rc<ConexionUi>> {
        self.pestana_activa().and_then(|p| p.conexion()).and_then(|c| self.conexion(c))
    }

    /// Base de la pestaña activa (`None` = la de su conexión).
    pub fn base_activa(&self) -> Option<String> {
        self.pestana_activa().and_then(|p| p.base())
    }

    /// Llama a `f` con la conexión del perfil, abriéndola si hace falta.
    pub fn con_conexion(self: &Rc<Self>, perfil: Uuid, f: impl FnOnce(Rc<ConexionUi>) + 'static) {
        if let Some(c) = self.conexion_de(perfil) {
            f(c);
            return;
        }
        {
            let mut ab = self.abriendo.borrow_mut();
            if let Some(cola) = ab.get_mut(&perfil) {
                cola.push(Box::new(f));
                return;
            }
            ab.insert(perfil, vec![Box::new(f)]);
        }
        let nombre = self.perfil(perfil).map(|p| p.nombre).unwrap_or_default();
        self.avisos.mostrar(&format!("Conectando con «{nombre}»…"), TipoAviso::Info);
        let pendiente = self.servicio.abrir(perfil);
        let app = self.clone();
        glib::spawn_future_local(async move {
            let r = pendiente.await;
            let cola = app.abriendo.borrow_mut().remove(&perfil).unwrap_or_default();
            match r {
                Ok(abierta) => {
                    let c = Rc::new(ConexionUi {
                        id: abierta.id,
                        catalogo: RefCell::new(Arc::new(Catalogo::vacio(abierta.info.motor.dialecto()))),
                        otros_catalogos: RefCell::new(HashMap::new()),
                        bases: RefCell::new(None),
                        perfil: abierta.perfil,
                        info: RefCell::new(abierta.info),
                        transaccion: Cell::new(false),
                        esperas: RefCell::new(Vec::new()),
                    });
                    app.conexiones.borrow_mut().insert(c.id, c.clone());
                    app.cambiar_prefs(|p| p.anotar_reciente(&perfil.to_string()));
                    let version = c.info.borrow().version_texto.clone();
                    if c.info.borrow().cifrado_antiguo {
                        // Conectada, pero sin el cifrado pedido: el aviso lo
                        // dice en lugar del «Conectado» de siempre.
                        let (texto, tipo) = aviso_cifrado_antiguo(&c.perfil.nombre, c.perfil.entorno);
                        app.avisos.mostrar(&texto, tipo);
                    } else {
                        app.avisos.mostrar(&format!("Conectado con «{}» ({})", c.perfil.nombre, crate::formato::recortar(&version, 40)), TipoAviso::Ok);
                    }
                    app.cargar_catalogo(&c);
                    if let Some(n) = app.navegador.borrow().clone() {
                        n.conexion_abierta(&c);
                    }
                    if let Some(i) = app.inicio.borrow().clone() {
                        i.refrescar();
                    }
                    for f in cola {
                        f(c.clone());
                    }
                }
                Err(e) => {
                    if let Some(n) = app.navegador.borrow().clone() {
                        n.conexion_fallida(perfil);
                    }
                    app.mostrar_error_motor(&format!("No se pudo conectar con «{nombre}»"), &e, None);
                }
            }
        });
    }

    /// Pide (o vuelve a pedir) el catálogo del asistente, el de la base de
    /// la conexión y los de las otras bases que se usan en las pestañas.
    pub fn cargar_catalogo(self: &Rc<Self>, c: &Rc<ConexionUi>) {
        let p = self.servicio.catalogo(c.id, c.ambito_catalogo(), true);
        let c2 = c.clone();
        let app = self.clone();
        glib::spawn_future_local(async move {
            match p.await {
                Ok(cat) => {
                    let cat = c2.ajustar_catalogo(cat, c2.base_trabajo().as_deref());
                    *c2.catalogo.borrow_mut() = cat;
                    // MySQL y MariaDB: los de las otras bases salen de este.
                    if matches!(c2.motor(), Motor::MySql | Motor::MariaDb) {
                        c2.otros_catalogos.borrow_mut().clear();
                    }
                    crate::pantallas::editor::catalogo_actualizado(&app, c2.id);
                }
                Err(e) => app.avisos.mostrar(&format!("No se pudo leer el catálogo de «{}»: {e}", c2.perfil.nombre), TipoAviso::Error),
            }
        });
        let otras: Vec<String> = c.otros_catalogos.borrow().keys().cloned().collect();
        for b in otras.into_iter().filter(|_| !matches!(c.motor(), Motor::MySql | Motor::MariaDb)) {
            self.leer_catalogo_de(c, &b, false);
        }
    }

    /// Bases de la conexión para los selectores (las pide la primera vez y
    /// llama a `f` cuando las tiene).
    pub fn con_bases(self: &Rc<Self>, c: &Rc<ConexionUi>, f: impl FnOnce(&[String]) + 'static) {
        if let Some(b) = c.bases.borrow().as_ref() {
            f(b);
            return;
        }
        let p: Option<Pendiente<Vec<String>>> = match c.motor() {
            Motor::Sqlite => None,
            Motor::SqlServer | Motor::Postgres => {
                let p = self.servicio.bases_de_datos(c.id);
                Some(self.servicio.lanzar(async move {
                    Ok(p.await?.into_iter().filter(|b| b.accesible && (!b.es_sistema || !b.nombre.starts_with("template"))).map(|b| b.nombre).collect())
                }))
            }
            Motor::MySql | Motor::MariaDb => {
                let p = self.servicio.esquemas(c.id, None);
                Some(self.servicio.lanzar(async move { Ok(p.await?.into_iter().filter(|e| !e.es_sistema).map(|e| e.nombre).collect()) }))
            }
        };
        let Some(p) = p else {
            f(&[]);
            return;
        };
        let c = c.clone();
        glib::spawn_future_local(async move {
            let lista = p.await.unwrap_or_default();
            *c.bases.borrow_mut() = Some(lista.clone());
            f(&lista);
        });
    }

    /// Llama a `f` con el catálogo de una base de la conexión: enseguida si
    /// ya se tiene (o es la de la conexión), o cuando llegue.
    pub fn con_catalogo_de(self: &Rc<Self>, c: &Rc<ConexionUi>, base: Option<&str>, f: impl FnOnce(Arc<Catalogo>) + 'static) {
        let cat = c.catalogo_de(base);
        let mysql = matches!(c.motor(), Motor::MySql | Motor::MariaDb);
        let Some(b) = base.filter(|b| !mysql && !c.es_base_de_la_conexion(Some(b)) && cat.tablas.is_empty()) else {
            f(cat);
            return;
        };
        self.avisos.mostrar(&format!("Leyendo las tablas de «{b}»…"), TipoAviso::Info);
        let p = self.servicio.catalogo(c.id, c.ambito_de(Some(b)), true);
        let (app, c, b) = (self.clone(), c.clone(), b.to_string());
        glib::spawn_future_local(async move {
            match p.await {
                Ok(cat) => {
                    let cat = c.ajustar_catalogo(cat, Some(&b));
                    c.otros_catalogos.borrow_mut().insert(b, cat.clone());
                    crate::pantallas::editor::catalogo_actualizado(&app, c.id);
                    f(cat);
                }
                Err(e) => app.mostrar_error_motor(&format!("No se pudieron leer las tablas de «{b}»"), &e, Some(&c)),
            }
        });
    }

    /// Pide el catálogo de otra base de la conexión si aún no se tiene (lo
    /// usan las pestañas que trabajan en otra base: autocompletado,
    /// validación, constructor, diagrama).
    pub fn cargar_catalogo_de(self: &Rc<Self>, c: &Rc<ConexionUi>, base: Option<&str>) {
        let Some(b) = base.filter(|b| !c.es_base_de_la_conexion(Some(b))) else { return };
        // MySQL y MariaDB: sale del catálogo de todo el servidor.
        if c.otros_catalogos.borrow().contains_key(b) || matches!(c.motor(), Motor::MySql | Motor::MariaDb) {
            return;
        }
        // Vacío mientras llega: no se vuelve a pedir.
        c.otros_catalogos.borrow_mut().insert(b.to_string(), Arc::new(Catalogo::vacio(c.dialecto())));
        self.leer_catalogo_de(c, b, true);
    }

    fn leer_catalogo_de(self: &Rc<Self>, c: &Rc<ConexionUi>, base: &str, rapido: bool) {
        let p = self.servicio.catalogo(c.id, c.ambito_de(Some(base)), rapido);
        let (c, app, b) = (c.clone(), self.clone(), base.to_string());
        glib::spawn_future_local(async move {
            match p.await {
                Ok(cat) => {
                    let cat = c.ajustar_catalogo(cat, Some(&b));
                    c.otros_catalogos.borrow_mut().insert(b, cat);
                    crate::pantallas::editor::catalogo_actualizado(&app, c.id);
                }
                Err(e) => app.avisos.mostrar(&format!("No se pudo leer el catálogo de «{b}»: {e}"), TipoAviso::Error),
            }
        });
    }

    /// Cierra una conexión y sus pestañas.
    pub fn cerrar_conexion(self: &Rc<Self>, id: IdConexion) {
        let paginas: Vec<u32> = (0..self.cuaderno.n_pages())
            .filter(|&i| self.pestana_en(i).and_then(|p| p.conexion()) == Some(id))
            .collect();
        for i in paginas.into_iter().rev() {
            self.quitar_pagina(i);
        }
        if let Some(c) = self.conexiones.borrow_mut().remove(&id) {
            c.cerrar_esperas();
            if let Some(n) = self.navegador.borrow().clone() {
                n.conexion_cerrada(c.perfil.id);
            }
        }
        let p = self.servicio.cerrar(id);
        let app = self.clone();
        glib::spawn_future_local(async move {
            let _ = p.await;
            if let Some(i) = app.inicio.borrow().clone() {
                i.refrescar();
            }
            app.al_cambiar_pestana();
        });
    }

    fn terminar_transaccion(self: &Rc<Self>, confirmar: bool) {
        let Some(c) = self.conexion_activa() else { return };
        if !c.transaccion.get() {
            self.avisos.mostrar("No hay ninguna transacción abierta", TipoAviso::Info);
            return;
        }
        let p = if confirmar { self.servicio.confirmar(c.id) } else { self.servicio.deshacer(c.id) };
        let app = self.clone();
        glib::spawn_future_local(async move {
            match p.await {
                Ok(()) => {
                    c.transaccion.set(false);
                    app.avisos.mostrar(if confirmar { "Transacción confirmada" } else { "Transacción deshecha" }, TipoAviso::Ok);
                }
                Err(e) => app.mostrar_error_motor("No se pudo terminar la transacción", &e, Some(&c)),
            }
            app.al_cambiar_pestana();
        });
    }

    /// Marca si la conexión tiene una transacción abierta y actualiza la barra.
    pub fn poner_transaccion(&self, c: &ConexionUi, abierta: bool) {
        c.transaccion.set(abierta);
        self.actualizar_estado();
    }

    // ──────────────────────────── Pestañas ────────────────────────────

    /// Añade una pestaña y la muestra.
    pub fn anadir_pestana(self: &Rc<Self>, p: Rc<dyn Pestana>) {
        let raiz = p.raiz();
        let cabecera = widgets::hbox(6);
        cabecera.add_css_class("pestana");
        let caja = widgets::vbox(2);
        let fila = widgets::hbox(6);
        let icono = widgets::icono(p.icono(), 14);
        icono.add_css_class("tipo");
        fila.append(&icono);
        let titulo = gtk::Label::new(Some(&p.titulo()));
        titulo.set_max_width_chars(28);
        titulo.set_ellipsize(gtk::pango::EllipsizeMode::End);
        fila.append(&titulo);
        let cerrar = gtk::Button::from_icon_name("window-close-symbolic");
        cerrar.add_css_class("plano");
        cerrar.set_tooltip_text(Some("Cerrar la pestaña (Ctrl+W)"));
        fila.append(&cerrar);
        caja.append(&fila);
        let color = p.conexion().and_then(|c| self.conexion(c)).and_then(|c| c.perfil.color_efectivo().map(str::to_string));
        let franja = widgets::franja(color.as_deref(), 3);
        franja.add_css_class("franja-entorno");
        caja.append(&franja);
        cabecera.append(&caja);
        if let Some(c) = p.conexion().and_then(|c| self.conexion(c)) {
            cabecera.set_tooltip_text(Some(&format!("{} — {}", p.titulo(), c.descripcion_en(p.base().as_deref()))));
        }
        let n = self.cuaderno.append_page(&raiz, Some(&cabecera));
        self.cuaderno.set_tab_reorderable(&raiz, true);
        self.pestanas.borrow_mut().push(p.clone());
        {
            let app = Rc::downgrade(self);
            let raiz2 = raiz.clone();
            cerrar.connect_clicked(move |_| {
                if let Some(app) = app.upgrade()
                    && let Some(i) = app.cuaderno.page_num(&raiz2)
                {
                    app.cerrar_pagina(i);
                }
            });
        }
        // Clic central: cerrar.
        let medio = gtk::GestureClick::new();
        medio.set_button(2);
        {
            let app = Rc::downgrade(self);
            let raiz2 = raiz.clone();
            medio.connect_released(move |_, _, _, _| {
                if let Some(app) = app.upgrade()
                    && let Some(i) = app.cuaderno.page_num(&raiz2)
                {
                    app.cerrar_pagina(i);
                }
            });
        }
        cabecera.add_controller(medio);
        self.pila.set_visible_child_name("trabajo");
        self.cuaderno.set_current_page(Some(n));
        self.al_cambiar_pestana();
    }

    /// Cambia el título visible de una pestaña.
    pub fn retitular(&self, raiz: &gtk::Widget, titulo: &str) {
        if let Some(cab) = self.cuaderno.tab_label(raiz)
            && let Some(l) = buscar_etiqueta(&cab)
        {
            l.set_text(titulo);
        }
    }

    fn pestana_en(&self, i: u32) -> Option<Rc<dyn Pestana>> {
        let w = self.cuaderno.nth_page(Some(i))?;
        self.pestanas.borrow().iter().find(|p| p.raiz() == w).cloned()
    }

    pub fn pestana_activa(&self) -> Option<Rc<dyn Pestana>> {
        if self.pila.visible_child_name().as_deref() != Some("trabajo") {
            return None;
        }
        self.cuaderno.current_page().and_then(|i| self.pestana_en(i))
    }

    /// Todas las pestañas (para buscar una ya abierta).
    pub fn pestanas(&self) -> Vec<Rc<dyn Pestana>> {
        self.pestanas.borrow().clone()
    }

    /// La pestaña con esa raíz, con su tipo concreto.
    pub fn pestana_como<T: Pestana>(&self, raiz: &gtk::Widget) -> Option<Rc<T>> {
        let p = self.pestanas.borrow().iter().find(|p| p.raiz() == *raiz).cloned()?;
        (p as Rc<dyn Any>).downcast::<T>().ok()
    }

    /// Muestra una pestaña ya abierta.
    pub fn mostrar_pestana(&self, raiz: &gtk::Widget) {
        if let Some(i) = self.cuaderno.page_num(raiz) {
            self.pila.set_visible_child_name("trabajo");
            self.cuaderno.set_current_page(Some(i));
        }
    }

    pub fn cerrar_pagina(self: &Rc<Self>, i: u32) {
        let Some(p) = self.pestana_en(i) else {
            self.cuaderno.remove_page(Some(i));
            return;
        };
        if p.puede_cerrar() {
            self.quitar_pagina(i);
            return;
        }
        let app = self.clone();
        widgets::confirmar(
            self.ventana.upcast_ref(),
            "Cerrar la pestaña",
            &format!("«{}» tiene cambios sin guardar. Si la cierra, se perderán.", p.titulo()),
            "Cerrar sin guardar",
            true,
            move || {
                let raiz = p.raiz();
                if let Some(i) = app.cuaderno.page_num(&raiz) {
                    app.quitar_pagina(i);
                }
            },
        );
    }

    fn quitar_pagina(&self, i: u32) {
        if let Some(p) = self.pestana_en(i) {
            p.al_cerrar();
            let raiz = p.raiz();
            self.pestanas.borrow_mut().retain(|x| x.raiz() != raiz);
        }
        self.cuaderno.remove_page(Some(i));
    }

    /// Muestra la pantalla de inicio.
    pub fn mostrar_inicio(&self) {
        self.pila.set_visible_child_name("inicio");
        if let Some(i) = self.inicio.borrow().clone() {
            i.refrescar();
        }
        self.al_cambiar_pestana();
    }

    /// Vuelve al área de trabajo si hay pestañas.
    pub fn mostrar_trabajo(&self) {
        if self.cuaderno.n_pages() > 0 {
            self.pila.set_visible_child_name("trabajo");
            self.al_cambiar_pestana();
        }
    }

    fn al_cambiar_pestana(&self) {
        if let Some(p) = self.pestana_activa() {
            p.al_activar();
        }
        self.actualizar_estado();
    }

    /// Barra de estado, chip de la conexión activa y borde de producción.
    pub fn actualizar_estado(&self) {
        let c = self.conexion_activa();
        let base = self.base_activa();
        widgets::vaciar(&self.chip_conexion);
        widgets::vaciar(&self.estado.motor);
        widgets::vaciar(&self.estado.transaccion);
        match &c {
            Some(c) => {
                self.chip_conexion.append(&crate::iconos::motor(c.motor(), 18));
                // La base es la de la pestaña activa.
                let descripcion = c.descripcion_en(base.as_deref());
                let nombre = gtk::Label::new(Some(&descripcion));
                nombre.set_ellipsize(gtk::pango::EllipsizeMode::End);
                nombre.set_max_width_chars(26);
                nombre.set_tooltip_text(Some(&descripcion));
                self.chip_conexion.append(&nombre);
                if c.perfil.entorno != Entorno::Ninguno {
                    self.chip_conexion.append(&widgets::chip_entorno(c.perfil.entorno));
                }
                if c.perfil.solo_lectura {
                    self.chip_conexion.append(&widgets::chip("solo lectura", "azul"));
                }
                // Cifrado de la conexión (salvo SQLite, que es un archivo).
                // En la propia máquina o por un túnel SSH no hace falta avisar.
                let remoto = !crate::pantallas::conexion::host_local(&c.perfil.host) && c.perfil.ssh.is_none();
                // Ir sin cifrar porque el servidor solo ofrece un TLS antiguo
                // se avisa siempre: es una rebaja respecto a lo pedido.
                let (cifrada, antiguo) = {
                    let i = c.info.borrow();
                    (i.cifrada.filter(|_| remoto || i.cifrado_antiguo), i.cifrado_antiguo)
                };
                if let Some((texto, clase, ayuda)) = estado_cifrado(cifrada, c.perfil.tls.modo, antiguo) {
                    let chip = widgets::chip(texto, clase);
                    chip.set_tooltip_text(Some(ayuda));
                    chip.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    chip.set_max_width_chars(30);
                    self.chip_conexion.append(&chip);
                }
                self.chip_conexion.set_visible(true);
                self.estado.motor.append(&crate::iconos::motor(c.motor(), 14));
                let info = c.info.borrow();
                self.estado.conexion.set_text(&format!(
                    "{} · {} · {}",
                    c.perfil.nombre,
                    crate::formato::recortar(&info.version_texto, 36),
                    if info.usuario.is_empty() { crate::formato::recortar(&c.perfil.destino_legible(), 60) } else { info.usuario.clone() }
                ));
                if c.transaccion.get() {
                    self.estado.transaccion.append(&widgets::etiqueta("● Transacción abierta", &["transaccion"]));
                    let si = widgets::boton("Confirmar", Some("object-select-symbolic"), "cristal");
                    si.set_action_name(Some("win.confirmar"));
                    si.set_tooltip_text(Some("Confirmar (Alt+Mayús+C)"));
                    let no = widgets::boton("Deshacer", Some("edit-undo-symbolic"), "peligro");
                    no.set_action_name(Some("win.deshacer"));
                    no.set_tooltip_text(Some("Deshacer (Alt+Mayús+R)"));
                    self.estado.transaccion.append(&si);
                    self.estado.transaccion.append(&no);
                    self.estado.transaccion.set_visible(true);
                } else {
                    self.estado.transaccion.set_visible(false);
                }
                if c.perfil.entorno == Entorno::Produccion {
                    self.ventana.add_css_class("produccion");
                } else {
                    self.ventana.remove_css_class("produccion");
                }
            }
            None => {
                self.chip_conexion.set_visible(false);
                self.estado.transaccion.set_visible(false);
                let n = self.conexiones.borrow().len();
                self.estado.conexion.set_text(&match n {
                    0 => "Sin conexiones abiertas".to_string(),
                    n => crate::formato::plural(n as u64, "conexión abierta", "conexiones abiertas"),
                });
                self.ventana.remove_css_class("produccion");
            }
        }
    }

    // ──────────────────────────── Errores y eventos ────────────────────────────

    /// Diálogo con un error del motor (traducido si viene del servidor).
    pub fn mostrar_error_motor(&self, titulo: &str, e: &dbcontroler_motor::Error, c: Option<&ConexionUi>) {
        let d = c.map(|c| c.dialecto()).unwrap_or(Dialecto::Postgres);
        let base = self.base_activa();
        let cat = c.map(|c| c.catalogo_de(base.as_deref()));
        let texto = match e.traducir(d, cat.as_deref()) {
            Some(t) => {
                let mut s = format!("{}\n\n{}", t.titulo, t.explicacion);
                if let Some(su) = t.sugerencia {
                    s.push_str(&format!("\n\n{su}"));
                }
                s.push_str(&format!("\n\nMensaje del servidor: {}", t.original.mensaje));
                s
            }
            None => explicar_error(e),
        };
        widgets::informar(self.ventana.upcast_ref(), titulo, &texto);
    }

    fn escuchar_eventos(self: &Rc<Self>, rx: async_channel::Receiver<EventoServicio>) {
        let app = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(ev) = rx.recv().await {
                let Some(app) = app.upgrade() else { break };
                match ev {
                    EventoServicio::Pregunta(Pregunta::HostSsh { host, puerto, algoritmo, huella, respuesta }) => {
                        app.preguntar_host(&host, puerto, &algoritmo, &huella, respuesta)
                    }
                    EventoServicio::Pregunta(Pregunta::Secreto { conexion, mensaje, respuesta }) => {
                        app.preguntar_secreto(conexion, &mensaje, respuesta)
                    }
                    EventoServicio::ConexionPerdida { conexion, error } => app.conexion_perdida(conexion, &error),
                    EventoServicio::Historial(_) => crate::pantallas::historial::refrescar_abiertos(&app),
                    EventoServicio::Aviso(t) => app.avisos.mostrar(&t, TipoAviso::Info),
                    #[allow(unreachable_patterns)]
                    _ => {}
                }
            }
        });
    }

    fn preguntar_host(&self, host: &str, puerto: u16, algoritmo: &str, huella: &str, resp: futures::channel::oneshot::Sender<bool>) {
        let cuerpo = widgets::vbox(12);
        cuerpo.append(&widgets::parrafo(
            &format!(
                "Es la primera vez que DBcontroler se conecta al servidor SSH {host}:{puerto}. Compruebe que la huella \
                 coincide con la del servidor antes de aceptarla."
            ),
            &[],
        ));
        let h = widgets::etiqueta(&format!("{algoritmo}\n{huella}"), &["monoespacio", "acento"]);
        h.set_selectable(true);
        cuerpo.append(&h);
        let resp = RefCell::new(Some(resp));
        widgets::dialogo_con_foco(
            self.ventana.upcast_ref(),
            "Servidor SSH nuevo",
            &cuerpo,
            &[("Rechazar", "cristal"), ("Confiar en este servidor", "principal")],
            Some(0),
            move |r, _| {
                if let Some(tx) = resp.borrow_mut().take() {
                    let _ = tx.send(r == Some(1));
                }
                true
            },
        );
    }

    fn preguntar_secreto(&self, conexion: Uuid, mensaje: &str, resp: futures::channel::oneshot::Sender<Option<(Secreto, bool)>>) {
        let nombre = self.perfil(conexion).map(|p| p.nombre).unwrap_or_default();
        let cuerpo = widgets::vbox(12);
        cuerpo.append(&widgets::parrafo(mensaje, &[]));
        let entrada = gtk::PasswordEntry::new();
        entrada.set_show_peek_icon(true);
        entrada.set_activates_default(true);
        cuerpo.append(&entrada);
        let guardar = gtk::CheckButton::with_label("Guardar en el llavero del sistema");
        guardar.set_active(!self.arranque.aislado);
        cuerpo.append(&guardar);
        let resp = RefCell::new(Some(resp));
        let e2 = entrada.clone();
        widgets::dialogo(
            self.ventana.upcast_ref(),
            &format!("Contraseña de «{nombre}»"),
            &cuerpo,
            &[("Cancelar", "cristal"), ("Conectar", "principal")],
            move |r, _| {
                if let Some(tx) = resp.borrow_mut().take() {
                    let v = (r == Some(1)).then(|| (Secreto::new(e2.text().to_string()), guardar.is_active()));
                    let _ = tx.send(v);
                }
                true
            },
        );
        glib::idle_add_local_once(move || {
            entrada.grab_focus();
        });
    }

    fn conexion_perdida(self: &Rc<Self>, id: IdConexion, error: &str) {
        let Some(c) = self.conexion(id) else { return };
        c.transaccion.set(false);
        let cuerpo = widgets::parrafo(
            &format!("Se ha perdido la conexión con «{}»: {error}\n\nSi había una transacción abierta, se ha deshecho.", c.perfil.nombre),
            &[],
        );
        cuerpo.set_max_width_chars(56);
        let app = self.clone();
        widgets::dialogo(
            self.ventana.upcast_ref(),
            "Conexión perdida",
            &cuerpo,
            &[("Cerrar la conexión", "cristal"), ("Reconectar", "principal")],
            move |r, _| {
                match r {
                    Some(1) => {
                        let p = app.servicio.reconectar(id);
                        let app2 = app.clone();
                        let c2 = c.clone();
                        glib::spawn_future_local(async move {
                            match p.await {
                                Ok(mut info) => {
                                    // La base de la conexión no cambia al
                                    // reconectar (cada pestaña pide la suya al
                                    // ejecutar).
                                    {
                                        let antes = c2.info.borrow();
                                        info.base_actual = antes.base_actual.clone();
                                        info.esquema_actual = antes.esquema_actual.clone();
                                    }
                                    *c2.info.borrow_mut() = info;
                                    app2.avisos.mostrar(&format!("Reconectado con «{}»", c2.perfil.nombre), TipoAviso::Ok);
                                    app2.cargar_catalogo(&c2);
                                }
                                Err(e) => app2.mostrar_error_motor("No se pudo reconectar", &e, Some(&c2)),
                            }
                            app2.actualizar_estado();
                        });
                    }
                    Some(0) => app.cerrar_conexion(id),
                    _ => {}
                }
                true
            },
        );
        self.actualizar_estado();
    }
}

/// Explicación en español de un error del motor que no viene del servidor.
pub fn explicar_error(e: &dbcontroler_motor::Error) -> String {
    use dbcontroler_motor::Error as E;
    match e {
        E::Autenticacion(m) => format!("El servidor no ha aceptado el usuario o la contraseña.\n\n{m}"),
        E::Inalcanzable(m) => format!("No se ha podido llegar al servidor: compruebe el nombre, el puerto y que el servidor está en marcha.\n\n{m}"),
        E::Conexion(m) => format!("La conexión ha fallado o se ha cortado.\n\n{m}"),
        E::NegociacionTls { .. } => e.explicacion().unwrap_or_else(|| e.to_string()),
        E::SoloLectura(n) => format!("La conexión «{n}» es de solo lectura: no se permiten cambios."),
        E::Cancelado => "Se canceló la operación.".into(),
        E::TiempoAgotado(s) => format!("La operación tardó más de {s} s y se canceló."),
        E::SinClave(m) => format!("No se puede editar sin una clave que identifique cada fila.\n\n{m}"),
        E::FilaCambiada { esperadas, afectadas } => format!(
            "Alguien ha cambiado la fila mientras la editaba (se esperaba cambiar {esperadas} y se cambiaron {afectadas}). \
             No se ha guardado nada: vuelva a cargar los datos."
        ),
        E::Llavero(m) => format!("No se pudo usar el llavero del sistema.\n\n{m}"),
        E::Ssh(m) => format!("Falló el túnel SSH.\n\n{m}"),
        E::Tls(m) => format!("Falló la conexión cifrada (TLS).\n\n{m}"),
        otro => otro.to_string(),
    }
}

/// Primera etiqueta dentro de un widget (título de una pestaña).
fn buscar_etiqueta(w: &gtk::Widget) -> Option<gtk::Label> {
    if let Some(l) = w.downcast_ref::<gtk::Label>() {
        return Some(l.clone());
    }
    let mut h = w.first_child();
    while let Some(x) = h {
        if let Some(l) = buscar_etiqueta(&x) {
            return Some(l);
        }
        h = x.next_sibling();
    }
    None
}

/// En modo aislado, siembra el llavero en memoria con las contraseñas de
/// `DBCONTROLER_CLAVES` («uuid=clave;uuid=clave»). Solo sirve para probar
/// la interfaz contra servidores privados de prueba.
fn sembrar_claves(servicio: &Servicio, llavero: Arc<dyn Llavero>) {
    use dbcontroler_motor::secretos::{ClaveSecreto, TipoSecreto};
    let Ok(v) = std::env::var("DBCONTROLER_CLAVES") else { return };
    for par in v.split(';') {
        let Some((id, clave)) = par.split_once('=') else { continue };
        let Ok(id) = Uuid::parse_str(id.trim()) else { continue };
        let l = llavero.clone();
        let clave = clave.to_string();
        let _ = servicio
            .lanzar(async move {
                l.guardar(&ClaveSecreto { conexion: id, tipo: TipoSecreto::Base }, "prueba", &Secreto::new(clave)).await
            })
            .esperar_bloqueando();
    }
}

/// Chip del cifrado de una conexión: texto, color y explicación. `None`
/// cuando no aplica (SQLite) o va cifrada y verificada. `cifrado_antiguo`:
/// va sin cifrar porque el servidor solo ofrece un TLS que se rechaza.
pub fn estado_cifrado(
    cifrada: Option<bool>,
    modo: dbcontroler_motor::perfil::ModoTls,
    cifrado_antiguo: bool,
) -> Option<(&'static str, &'static str, &'static str)> {
    use dbcontroler_motor::perfil::ModoTls;
    if cifrado_antiguo {
        return Some((dbcontroler_motor::tls::MARCA_CIFRADO_ANTIGUO, "rojo", AYUDA_CIFRADO_ANTIGUO));
    }
    match (cifrada?, modo) {
        (false, _) => Some(("sin cifrar", "rojo", "La conexión va sin cifrar: los datos viajan en claro por la red.")),
        (true, ModoTls::VerificarCa | ModoTls::VerificarTodo) => None,
        (true, _) => Some(("cifrada sin verificar", "ambar", "La conexión va cifrada, pero no se ha comprobado el certificado del servidor.")),
    }
}

/// Explicación del chip y del aviso de una conexión que va sin cifrar
/// porque el servidor solo ofrece un TLS antiguo.
pub const AYUDA_CIFRADO_ANTIGUO: &str = "El servidor anuncia TLS, pero solo ofrece versiones o cifrados antiguos (TLS 1.0 o 1.1, \
     cifrados obsoletos) que DBcontroler rechaza por seguridad. Como el cifrado está en «Cifrar si el servidor puede», se ha conectado \
     sin cifrar: los datos viajan en claro por la red. Para cifrar, actualice o configure TLS 1.2 o superior en el servidor.";

/// Aviso al conectar sin cifrar por un TLS antiguo: texto y si debe verse
/// como un error (en producción, más visible).
pub fn aviso_cifrado_antiguo(nombre: &str, entorno: Entorno) -> (String, TipoAviso) {
    if entorno == Entorno::Produccion {
        (
            format!(
                "Atención: conectado con «{nombre}», de PRODUCCIÓN, SIN CIFRAR: el servidor solo ofrece un cifrado antiguo y los datos viajan en claro por la red."
            ),
            TipoAviso::Error,
        )
    } else {
        (
            format!("Conectado con «{nombre}», pero {}: los datos viajan en claro por la red.", dbcontroler_motor::tls::MARCA_CIFRADO_ANTIGUO),
            TipoAviso::Info,
        )
    }
}

#[cfg(test)]
mod tests_cifrado {
    use super::*;
    use dbcontroler_motor::perfil::ModoTls;

    #[test]
    fn chip_de_cifrado() {
        assert_eq!(estado_cifrado(None, ModoTls::Desactivado, false), None);
        assert_eq!(estado_cifrado(Some(false), ModoTls::Preferido, false).map(|x| x.0), Some("sin cifrar"));
        assert_eq!(estado_cifrado(Some(true), ModoTls::Requerido, false).map(|x| x.0), Some("cifrada sin verificar"));
        assert_eq!(estado_cifrado(Some(true), ModoTls::VerificarTodo, false), None);
        let (texto, clase, _) = estado_cifrado(Some(false), ModoTls::Preferido, true).unwrap();
        assert_eq!(texto, "sin cifrar (el servidor solo ofrece un cifrado antiguo)");
        assert_eq!(clase, "rojo");
    }

    #[test]
    fn aviso_de_cifrado_antiguo() {
        let (t, tipo) = aviso_cifrado_antiguo("Ventas", Entorno::Desarrollo);
        assert!(t.contains("sin cifrar (el servidor solo ofrece un cifrado antiguo)"));
        assert_eq!(tipo, TipoAviso::Info);
        let (t, tipo) = aviso_cifrado_antiguo("Ventas", Entorno::Produccion);
        assert!(t.contains("PRODUCCIÓN"));
        assert_eq!(tipo, TipoAviso::Error);
    }

    #[test]
    fn mensajes_de_conexion() {
        use dbcontroler_motor::Error as E;
        let llegar = "No se ha podido llegar al servidor";
        assert!(explicar_error(&E::Inalcanzable("Connection refused (os error 111)".into())).starts_with(llegar));
        let tls = explicar_error(&E::NegociacionTls { detalle: "received fatal alert: HandshakeFailure".into(), inicio_siempre_cifrado: false });
        assert!(!tls.contains(llegar));
        assert!(tls.starts_with("El servidor ha respondido, pero no se ha podido acordar el cifrado"));
        assert!(tls.ends_with("Detalle técnico: received fatal alert: HandshakeFailure"));
        assert!(!explicar_error(&E::Autenticacion("Access denied".into())).contains(llegar));
        assert!(!explicar_error(&E::Conexion("Connection reset by peer".into())).contains(llegar));
        assert!(!explicar_error(&E::Tls("invalid peer certificate: UnknownIssuer".into())).contains(llegar));
    }
}
