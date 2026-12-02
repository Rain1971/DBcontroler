//! Usuarios, roles y permisos de una conexión: la lista de cuentas a la
//! izquierda y, a la derecha, el editor de la elegida (datos, roles y
//! permisos por ámbito). Los cambios se hacen sobre una copia de la cuenta
//! y no se ejecuta nada hasta «Aplicar», que enseña antes el SQL.
//!
//! Qué se lee y qué SQL se genera lo decide `dbcontroler_sql::usuarios`
//! para cada motor; aquí solo se ejecutan sus consultas y se pinta.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use dbcontroler_motor::fachada::IdConexion;
use dbcontroler_motor::perfil::Entorno;
use dbcontroler_motor::sql::usuarios::{
    self, AmbitoPermiso, Atributo, Cambio, Conjunto, ConsultaLectura, Cuenta, DetalleCuenta, EstadoPermiso, Permiso, TipoCuenta, TipoObjetoPermiso,
};
use dbcontroler_motor::sql::{Catalogo, TablaCat, TipoTablaCat};
use dbcontroler_motor::{Dialecto, Fila, Motor};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::{App, ConexionUi, Pestana};
use crate::widgets::{self, TipoAviso};

// --------------------------------------------------------------------------
// Lógica sin interfaz
// --------------------------------------------------------------------------

/// Conjunto de [`usuarios`] a partir de un resultado: los NULL quedan como
/// `None` y el resto, como el texto que se mostraría en una celda.
pub fn conjunto(columnas: Vec<String>, filas: &[Fila]) -> Conjunto {
    Conjunto {
        columnas,
        filas: filas.iter().map(|f| f.iter().map(|v| if v.es_nulo() { None } else { Some(v.mostrar()) }).collect()).collect(),
    }
}

/// Estado siguiente de una casilla de permiso al pulsarla: sin permiso →
/// concedido → con delegación → denegado (solo si el motor tiene `DENY`)
/// → sin permiso.
pub fn siguiente_estado(actual: Option<EstadoPermiso>, denegar: bool) -> Option<EstadoPermiso> {
    match actual {
        None => Some(EstadoPermiso::Concedido),
        Some(EstadoPermiso::Concedido) => Some(EstadoPermiso::ConDelegacion),
        Some(EstadoPermiso::ConDelegacion) if denegar => Some(EstadoPermiso::Denegado),
        Some(EstadoPermiso::ConDelegacion) | Some(EstadoPermiso::Denegado) => None,
    }
}

/// Estado de un privilegio sobre un ámbito (el permiso de todo el objeto,
/// no los de columnas sueltas).
pub fn estado_de(permisos: &[Permiso], ambito: &AmbitoPermiso, privilegio: &str) -> Option<EstadoPermiso> {
    permisos
        .iter()
        .find(|p| p.columnas.is_empty() && p.ambito == *ambito && p.privilegio.eq_ignore_ascii_case(privilegio))
        .map(|p| p.estado)
}

/// Pone (o quita, con `None`) un privilegio sobre un ámbito.
pub fn poner_estado(permisos: &mut Vec<Permiso>, ambito: &AmbitoPermiso, privilegio: &str, estado: Option<EstadoPermiso>) {
    let es = |p: &Permiso| p.columnas.is_empty() && p.ambito == *ambito && p.privilegio.eq_ignore_ascii_case(privilegio);
    match estado {
        None => permisos.retain(|p| !es(p)),
        Some(e) => match permisos.iter_mut().find(|p| es(p)) {
            Some(p) => p.estado = e,
            None => permisos.push(Permiso { privilegio: privilegio.to_uppercase(), ambito: ambito.clone(), estado: e, columnas: Vec::new() }),
        },
    }
}

/// Atajos de cada fila de permisos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Atajo {
    SoloLectura,
    LecturaEscritura,
    Todo,
    Nada,
}

/// Privilegios que solo leen.
const LECTURA: [&str; 5] = ["SELECT", "USAGE", "CONNECT", "SHOW VIEW", "VIEW DEFINITION"];
/// Privilegios que, con los de lectura, cambian datos (no estructura).
const ESCRITURA: [&str; 4] = ["INSERT", "UPDATE", "DELETE", "EXECUTE"];
/// Privilegios que no se dan con «Todo»: el conjunto (que ya se da casilla a
/// casilla) y el de delegar (que es el estado «con delegación»).
const FUERA_DE_TODO: [&str; 3] = ["ALL", "ALL PRIVILEGES", "GRANT OPTION"];

fn quiere(atajo: Atajo, privilegio: &str, solo: bool) -> bool {
    let p = privilegio.to_uppercase();
    match atajo {
        Atajo::SoloLectura => LECTURA.contains(&p.as_str()),
        Atajo::LecturaEscritura => LECTURA.contains(&p.as_str()) || ESCRITURA.contains(&p.as_str()),
        // Si el único privilegio es ALL, «Todo» es ese.
        Atajo::Todo => solo || !FUERA_DE_TODO.contains(&p.as_str()),
        Atajo::Nada => false,
    }
}

/// Aplica un atajo a los privilegios de un ámbito: concede los que tocan
/// (los que ya estaban concedidos, con delegación o no, se quedan como
/// estaban; los denegados pasan a concedidos) y quita los demás.
pub fn aplicar_atajo(permisos: &mut Vec<Permiso>, ambito: &AmbitoPermiso, disponibles: &[String], atajo: Atajo) {
    let solo = disponibles.len() == 1;
    for p in disponibles {
        if quiere(atajo, p, solo) {
            if matches!(estado_de(permisos, ambito, p), None | Some(EstadoPermiso::Denegado)) {
                poner_estado(permisos, ambito, p, Some(EstadoPermiso::Concedido));
            }
        } else {
            poner_estado(permisos, ambito, p, None);
        }
    }
}

/// Privilegios con casilla en un ámbito: los que ofrece el motor y,
/// después, los que la cuenta tenga y el motor no liste.
pub fn privilegios_de(d: Dialecto, ambito: &AmbitoPermiso, permisos: &[Permiso]) -> Vec<String> {
    let mut v: Vec<String> = usuarios::privilegios(d, ambito).iter().map(|p| p.to_string()).collect();
    for p in permisos.iter().filter(|p| p.columnas.is_empty() && p.ambito == *ambito) {
        if !v.iter().any(|x| x.eq_ignore_ascii_case(&p.privilegio)) {
            v.push(p.privilegio.clone());
        }
    }
    v
}

/// Ámbitos de unos permisos, sin repetir y en su orden.
pub fn ambitos_de(permisos: &[Permiso]) -> Vec<AmbitoPermiso> {
    let mut v: Vec<AmbitoPermiso> = Vec::new();
    for p in permisos {
        if !v.contains(&p.ambito) {
            v.push(p.ambito.clone());
        }
    }
    v
}

/// Los mismos cambios con las contraseñas tapadas (para enseñar el SQL).
pub fn enmascarar(cambios: &[Cambio]) -> Vec<Cambio> {
    const TAPADA: &str = "********";
    cambios
        .iter()
        .cloned()
        .map(|c| match c {
            Cambio::Crear { cuenta, clave: Some(_) } => Cambio::Crear { cuenta, clave: Some(TAPADA.into()) },
            Cambio::CambiarClave { cuenta, .. } => Cambio::CambiarClave { cuenta, clave: TAPADA.into() },
            Cambio::CambiarClaveSinPolitica { cuenta, .. } => Cambio::CambiarClaveSinPolitica { cuenta, clave: TAPADA.into() },
            c => c,
        })
        .collect()
}

/// Texto con que una cuenta aparece en [`Cuenta::miembro_de`] de otra: el
/// nombre o, en MySQL y MariaDB con host distinto de `%`, `nombre@host`.
pub fn id_rol(rol: &Cuenta) -> String {
    match rol.host.as_deref() {
        Some("%") | None => rol.nombre.clone(),
        Some(_) => usuarios::id_cuenta(rol),
    }
}

/// ¿Está `rol` en la lista (con cualquiera de sus dos formas)?
pub fn es_miembro(lista: &[String], rol: &Cuenta) -> bool {
    let (a, b) = (id_rol(rol), usuarios::id_cuenta(rol));
    lista.iter().any(|x| x.eq_ignore_ascii_case(&a) || x.eq_ignore_ascii_case(&b))
}

/// Mete o saca un rol de la lista.
pub fn poner_miembro(lista: &mut Vec<String>, rol: &Cuenta, si: bool) {
    let (a, b) = (id_rol(rol), usuarios::id_cuenta(rol));
    lista.retain(|x| !x.eq_ignore_ascii_case(&a) && !x.eq_ignore_ascii_case(&b));
    if si {
        lista.push(a);
    }
}

/// Lo que se está editando: la cuenta como está en el servidor (`antes`)
/// y como la deja el usuario (`despues`).
#[derive(Debug, Clone, Default)]
pub struct Edicion {
    pub nueva: bool,
    pub antes: DetalleCuenta,
    pub despues: DetalleCuenta,
    pub clave: String,
    pub clave2: String,
    /// Ámbitos con fila en la tabla de permisos: los de sus permisos y los
    /// que se añaden con «Añadir permisos sobre…».
    pub ambitos: Vec<AmbitoPermiso>,
    /// Los permisos aún se están leyendo.
    pub cargando: bool,
    /// No se pudieron leer los permisos (no se dejan editar).
    pub error_permisos: Option<String>,
    /// Motor, para calcular los cambios con sus reglas (en MySQL y MariaDB
    /// la delegación es de todo el nivel).
    pub dialecto: Option<Dialecto>,
    /// Cuenta nueva hecha duplicando esta (`nombre@host`).
    pub origen: Option<String>,
}

impl Edicion {
    fn de(cuenta: Cuenta, nueva: bool) -> Edicion {
        let d = DetalleCuenta { cuenta, permisos: Vec::new() };
        Edicion { nueva, antes: d.clone(), despues: d, cargando: !nueva, ..Default::default() }
    }

    /// Cambios que hay que ejecutar.
    pub fn cambios(&self) -> Vec<Cambio> {
        let clave = Some(self.clave.as_str()).filter(|c| !c.is_empty());
        match (self.nueva, self.dialecto) {
            (true, _) => usuarios::cambios_crear(&self.despues, clave),
            (false, Some(d)) => usuarios::diferencias_en(d, &self.antes, &self.despues, clave),
            (false, None) => usuarios::diferencias(&self.antes, &self.despues, clave),
        }
    }

    /// ¿Se perdería algo al dejarla? Una cuenta nueva sin nombre ni
    /// contraseña todavía no tiene nada.
    pub fn pendiente(&self) -> bool {
        if self.nueva {
            self.origen.is_some() || !self.despues.cuenta.nombre.trim().is_empty() || !self.clave.is_empty()
        } else {
            !self.cambios().is_empty()
        }
    }

    /// Comprueba lo escrito antes de aplicarlo.
    pub fn validar(&self, d: Dialecto) -> Result<(), String> {
        let c = &self.despues.cuenta;
        usuarios::validar_nombre(d, &c.nombre).map_err(|e| e.to_string())?;
        if lleva_host(d, c.tipo) && c.host.as_deref().is_none_or(|h| h.trim().is_empty()) {
            return Err("Escriba el equipo desde el que puede entrar (% = desde cualquiera)".into());
        }
        if (self.nueva || !self.clave.is_empty()) && self.clave != self.clave2 {
            return Err("Las dos contraseñas no coinciden".into());
        }
        if let Some(u) = &c.usuario_en_base
            && u.trim().is_empty()
        {
            return Err("Escriba el nombre del usuario en la base".into());
        }
        Ok(())
    }
}

/// Atributos con que empieza una cuenta nueva: los que el servidor pone
/// de serie a un usuario (`LOGIN`, `INHERIT`, `CHECK_POLICY`).
fn atributos_iniciales(d: Dialecto, tipo: TipoCuenta) -> Vec<Atributo> {
    usuarios::atributos(d)
        .iter()
        .map(|i| i.atributo)
        .filter(|a| match a {
            Atributo::Entrar => tipo == TipoCuenta::Usuario,
            Atributo::Heredar => true,
            Atributo::PoliticaClaves => tipo == TipoCuenta::Usuario,
            _ => false,
        })
        .collect()
}

/// Clases de ámbito del selector «Añadir permisos sobre…».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clase {
    Servidor,
    Base,
    Esquema,
    TodasLasTablas,
    Objeto,
}

/// Ámbito de una tabla o vista del catálogo. En MySQL y MariaDB el esquema
/// del catálogo es la base (`base.tabla`); en PostgreSQL y SQL Server, la
/// tabla es de la base de trabajo y va con su esquema.
fn ambito_tabla(m: Motor, t: &TablaCat, cat: &Catalogo) -> AmbitoPermiso {
    let tipo = match t.tipo {
        TipoTablaCat::Vista | TipoTablaCat::VistaMaterializada => TipoObjetoPermiso::Vista,
        _ => TipoObjetoPermiso::Tabla,
    };
    match m {
        Motor::MySql | Motor::MariaDb => AmbitoPermiso::Objeto {
            base: t.tabla.esquema.clone().or_else(|| cat.base.clone()),
            esquema: None,
            nombre: t.tabla.nombre.clone(),
            tipo,
        },
        _ => AmbitoPermiso::Objeto {
            base: None,
            esquema: t.tabla.esquema.clone().or_else(|| cat.esquema_por_defecto.clone()),
            nombre: t.tabla.nombre.clone(),
            tipo,
        },
    }
}

/// Ámbitos que se ofrecen para una clase.
fn opciones_de(clase: Clase, m: Motor, base: Option<&str>, bases: &[String], cat: &Catalogo) -> Vec<AmbitoPermiso> {
    let mut esquemas: Vec<String> = cat.esquemas.clone();
    for t in &cat.tablas {
        if let Some(e) = &t.tabla.esquema
            && !esquemas.contains(e)
        {
            esquemas.push(e.clone());
        }
    }
    match clase {
        Clase::Servidor => vec![AmbitoPermiso::Servidor],
        // SQL Server: los permisos de base son los de la base de trabajo.
        Clase::Base if m == Motor::SqlServer => base.map(|b| AmbitoPermiso::Base(b.to_string())).into_iter().collect(),
        // En MySQL y MariaDB, con `_` y `%` escapados: si no, el permiso
        // valdría para todas las bases que encajen con el patrón.
        Clase::Base => bases.iter().map(|b| AmbitoPermiso::Base(usuarios::base_para_permiso(m.dialecto(), b))).collect(),
        Clase::Esquema => esquemas.into_iter().map(|e| AmbitoPermiso::Esquema { base: None, esquema: e }).collect(),
        Clase::TodasLasTablas => esquemas.into_iter().map(|e| AmbitoPermiso::TodasLasTablas { esquema: e }).collect(),
        Clase::Objeto => cat.tablas.iter().map(|t| ambito_tabla(m, t, cat)).collect(),
    }
}

// --------------------------------------------------------------------------
// Pestaña
// --------------------------------------------------------------------------

pub struct PestanaUsuarios {
    app: Weak<App>,
    raiz: gtk::Box,
    c: Rc<ConexionUi>,
    cuentas: RefCell<Vec<Cuenta>>,
    /// Cuenta (posición en `cuentas`) de cada fila de la lista.
    en_lista: RefCell<Vec<usize>>,
    edicion: RefCell<Option<Edicion>>,
    lista: gtk::ListBox,
    pila_lista: gtk::Stack,
    error_lista: gtk::Box,
    buscar: gtk::SearchEntry,
    sistema: gtk::Switch,
    editor: gtk::Box,
    caja_permisos: RefCell<gtk::Box>,
    resumen: gtk::Label,
    ver_sql: gtk::Button,
    descartar: gtk::Button,
    aplicar: gtk::Button,
    borrar: gtk::Button,
    /// Mientras se rellena o se marca la lista desde el programa, para no
    /// tomarlo como una elección del usuario.
    ignorar_seleccion: Cell<bool>,
    /// Número de la última lectura de permisos (las respuestas de una
    /// cuenta que ya no se está editando se tiran).
    lectura: Cell<u64>,
    /// Lo que se pidió al aplicar: al volver a leer la cuenta se compara
    /// con lo que de verdad ha quedado en el servidor.
    esperado: RefCell<Option<DetalleCuenta>>,
}

/// Abre la pestaña de usuarios de una conexión (o la muestra si ya está).
pub fn abrir(app: &Rc<App>, c: &Rc<ConexionUi>) {
    for p in app.pestanas() {
        if let Some(s) = p.como_any().downcast_ref::<PestanaUsuarios>()
            && s.c.id == c.id
        {
            app.mostrar_pestana(&p.raiz());
            return;
        }
    }
    let d = c.dialecto();
    let raiz = widgets::vbox(12);
    raiz.set_margin_top(14);
    raiz.set_margin_start(18);
    raiz.set_margin_end(18);
    raiz.set_margin_bottom(14);
    let (cab, _, acciones) = widgets::cabecera(&format!("Usuarios y permisos de «{}»", c.perfil.nombre), &c.perfil.destino_legible());
    if c.perfil.entorno != Entorno::Ninguno {
        acciones.append(&widgets::chip_entorno(c.perfil.entorno));
    }
    let refrescar = widgets::boton("Refrescar", Some("view-refresh-symbolic"), "cristal");
    raiz.append(&cab);

    // Izquierda: lista de cuentas.
    let izq = widgets::tarjeta(8);
    izq.set_width_request(260);
    let buscar = gtk::SearchEntry::new();
    buscar.set_placeholder_text(Some("Buscar cuentas…"));
    izq.append(&buscar);
    let sistema = gtk::Switch::new();
    let fila_sistema = widgets::fila_ajuste("Mostrar cuentas del sistema", "", &sistema);
    fila_sistema.add_css_class("pequeno");
    izq.append(&fila_sistema);
    let lista = gtk::ListBox::new();
    lista.add_css_class("cristal");
    lista.set_selection_mode(gtk::SelectionMode::Single);
    let pila_lista = gtk::Stack::new();
    pila_lista.set_vexpand(true);
    pila_lista.add_named(&widgets::desplazable(&lista), Some("lista"));
    let cargando = widgets::vbox(8);
    cargando.set_valign(gtk::Align::Center);
    cargando.append(&widgets::rueda());
    cargando.append(&widgets::etiqueta("Leyendo las cuentas…", &["dim"]));
    cargando.set_halign(gtk::Align::Center);
    pila_lista.add_named(&cargando, Some("cargando"));
    pila_lista.add_named(&widgets::vacio("system-users-symbolic", "Sin cuentas", "No hay cuentas que coincidan.", None), Some("vacia"));
    let error_lista = widgets::vbox(8);
    pila_lista.add_named(&widgets::desplazable(&error_lista), Some("error"));
    izq.append(&pila_lista);
    let botones = widgets::hbox(6);
    let nuevo_usuario = widgets::boton("Nuevo usuario", Some("list-add-symbolic"), "cristal");
    nuevo_usuario.add_css_class("compacto");
    botones.append(&nuevo_usuario);
    let nuevo_rol = widgets::boton("Nuevo rol", Some("list-add-symbolic"), "cristal");
    nuevo_rol.add_css_class("compacto");
    if usuarios::admite_roles(d) {
        botones.append(&nuevo_rol);
    }
    izq.append(&botones);

    // Derecha: editor y pie con los cambios.
    let der = widgets::vbox(10);
    der.set_hexpand(true);
    let editor = widgets::vbox(14);
    editor.set_margin_start(4);
    editor.set_margin_end(10);
    der.append(&widgets::desplazable(&editor));
    let pie = widgets::tarjeta(0);
    let fila_pie = widgets::hbox(8);
    let borrar = widgets::boton("Borrar cuenta", Some("user-trash-symbolic"), "cristal");
    borrar.add_css_class("error-texto");
    fila_pie.append(&borrar);
    let resumen = widgets::etiqueta("", &["dim", "pequeno"]);
    resumen.set_hexpand(true);
    resumen.set_ellipsize(gtk::pango::EllipsizeMode::End);
    fila_pie.append(&resumen);
    let ver_sql = widgets::boton("Ver SQL", Some("text-x-generic-symbolic"), "cristal");
    let descartar = widgets::boton("Descartar", Some("edit-undo-symbolic"), "cristal");
    let aplicar = widgets::boton("Aplicar", Some("object-select-symbolic"), "principal");
    fila_pie.append(&ver_sql);
    fila_pie.append(&descartar);
    fila_pie.append(&aplicar);
    pie.append(&fila_pie);
    der.append(&pie);

    let p = Rc::new(PestanaUsuarios {
        app: Rc::downgrade(app),
        raiz: raiz.clone(),
        c: c.clone(),
        cuentas: RefCell::new(Vec::new()),
        en_lista: RefCell::new(Vec::new()),
        edicion: RefCell::new(None),
        lista,
        pila_lista,
        error_lista,
        buscar,
        sistema,
        editor,
        caja_permisos: RefCell::new(widgets::vbox(10)),
        resumen,
        ver_sql,
        descartar,
        aplicar,
        borrar,
        ignorar_seleccion: Cell::new(false),
        lectura: Cell::new(0),
        esperado: RefCell::new(None),
    });

    if !usuarios::admite(d) {
        raiz.append(&widgets::vacio(
            "system-users-symbolic",
            "SQLite no tiene usuarios ni permisos",
            "Es un archivo local: puede leerlo o cambiarlo quien tenga permiso sobre el archivo en el sistema. No hay cuentas, roles ni GRANT.",
            None,
        ));
        app.anadir_pestana(p);
        return;
    }
    acciones.append(&refrescar);
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_vexpand(true);
    paned.set_start_child(Some(&izq));
    paned.set_end_child(Some(&der));
    paned.set_resize_start_child(false);
    paned.set_shrink_start_child(false);
    paned.set_shrink_end_child(false);
    paned.set_position(300);
    raiz.append(&paned);

    let yo = Rc::downgrade(&p);
    refrescar.connect_clicked(move |_| {
        if let Some(p) = yo.upgrade() {
            p.refrescar();
        }
    });
    let yo = Rc::downgrade(&p);
    p.buscar.connect_search_changed(move |_| {
        if let Some(p) = yo.upgrade() {
            p.pintar_lista();
        }
    });
    let yo = Rc::downgrade(&p);
    p.sistema.connect_active_notify(move |_| {
        if let Some(p) = yo.upgrade() {
            p.pintar_lista();
            // Los roles del sistema también se ofrecen en «Roles».
            p.construir_editor();
        }
    });
    let yo = Rc::downgrade(&p);
    p.lista.connect_row_selected(move |_, fila| {
        let Some(p) = yo.upgrade() else { return };
        if p.ignorar_seleccion.get() {
            return;
        }
        let Some(fila) = fila else { return };
        let Some(i) = p.en_lista.borrow().get(fila.index() as usize).copied() else { return };
        let Some(cuenta) = p.cuentas.borrow().get(i).cloned() else { return };
        let misma = p.edicion.borrow().as_ref().is_some_and(|e| !e.nueva && e.antes.cuenta.misma(&cuenta));
        if misma {
            return;
        }
        let yo = Rc::downgrade(&p);
        p.tras_descartar(Rc::new(move || {
            if let Some(p) = yo.upgrade() {
                p.elegir(cuenta.clone(), false);
            }
        }));
    });
    // Menú contextual de la lista.
    let clic = gtk::GestureClick::new();
    clic.set_button(3);
    let yo = Rc::downgrade(&p);
    clic.connect_pressed(move |_, _, x, y| {
        let Some(p) = yo.upgrade() else { return };
        let Some(fila) = p.lista.row_at_y(y as i32) else { return };
        let Some(i) = p.en_lista.borrow().get(fila.index() as usize).copied() else { return };
        let Some(cuenta) = p.cuentas.borrow().get(i).cloned() else { return };
        if !usuarios::se_puede_duplicar(&cuenta) {
            return;
        }
        let yo = Rc::downgrade(&p);
        let duplicar: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(p) = yo.upgrade() {
                p.duplicar(cuenta.clone());
            }
        });
        let punto = p.lista.compute_point(&fila, &gtk::graphene::Point::new(x as f32, y as f32)).unwrap_or_else(|| gtk::graphene::Point::new(x as f32, 0.0));
        widgets::menu_en(&fila, f64::from(punto.x()), f64::from(punto.y()), vec![("Duplicar con otro nombre…".to_string(), "edit-copy-symbolic", duplicar)]);
    });
    p.lista.add_controller(clic);
    for (b, tipo) in [(&nuevo_usuario, TipoCuenta::Usuario), (&nuevo_rol, TipoCuenta::Rol)] {
        let yo = Rc::downgrade(&p);
        b.connect_clicked(move |_| {
            let Some(p) = yo.upgrade() else { return };
            let yo = Rc::downgrade(&p);
            p.tras_descartar(Rc::new(move || {
                let Some(p) = yo.upgrade() else { return };
                let d = p.c.dialecto();
                let cuenta = Cuenta {
                    tipo,
                    host: lleva_host(d, tipo).then(|| "%".to_string()),
                    atributos: atributos_iniciales(d, tipo),
                    // En SQL Server, «Nuevo rol» crea un rol de la base de trabajo.
                    autenticacion: (d == Dialecto::SqlServer && tipo == TipoCuenta::Rol).then(|| "DATABASE_ROLE".to_string()),
                    ..Default::default()
                };
                p.elegir(cuenta, true);
            }));
        });
    }
    let yo = Rc::downgrade(&p);
    p.ver_sql.connect_clicked(move |_| {
        if let Some(p) = yo.upgrade() {
            p.mostrar_sql();
        }
    });
    let yo = Rc::downgrade(&p);
    p.descartar.connect_clicked(move |_| {
        if let Some(p) = yo.upgrade() {
            p.descartar_cambios();
        }
    });
    let yo = Rc::downgrade(&p);
    p.aplicar.connect_clicked(move |_| {
        if let Some(p) = yo.upgrade() {
            p.confirmar_aplicar();
        }
    });
    let yo = Rc::downgrade(&p);
    p.borrar.connect_clicked(move |_| {
        if let Some(p) = yo.upgrade() {
            p.confirmar_borrar();
        }
    });

    app.anadir_pestana(p.clone());
    p.construir_editor();
    p.recargar(None);
}

/// Elige la primera cuenta de la lista de la pestaña de usuarios de una
/// conexión (para las capturas de la documentación).
pub fn elegir_primera(app: &Rc<App>, c: &Rc<ConexionUi>) {
    for p in app.pestanas() {
        if let Some(s) = p.como_any().downcast_ref::<PestanaUsuarios>()
            && s.c.id == c.id
            && let Some(f) = s.lista.row_at_index(0)
        {
            s.lista.select_row(Some(&f));
        }
    }
}

/// Ejecuta consultas de lectura una a una en `base`. Una opcional que
/// falla da `None`; una obligatoria que falla, el error.
async fn leer(app: &App, c: &ConexionUi, consultas: &[ConsultaLectura], base: Option<String>) -> Result<Vec<Option<Conjunto>>, String> {
    let mut v = Vec::with_capacity(consultas.len());
    for q in consultas {
        let fallo = match crate::pantallas::ejecutar_interno(app, c, &q.sql, false, None, base.clone()).await {
            Ok(r) if r.errores.is_empty() => {
                let x = r
                    .conjuntos
                    .into_iter()
                    .next()
                    .map(|(cols, filas)| conjunto(cols.iter().map(|c| c.nombre.clone()).collect(), &filas))
                    .unwrap_or_default();
                v.push(Some(x));
                continue;
            }
            Ok(r) => r.errores.join("\n"),
            Err(e) => crate::app::explicar_error(&e),
        };
        if q.opcional {
            v.push(None);
        } else {
            return Err(fallo);
        }
    }
    Ok(v)
}

/// Dónde guarda cada motor las cuentas (para explicar un error de lectura).
fn tablas_de_cuentas(m: Motor) -> &'static str {
    match m {
        Motor::MySql | Motor::MariaDb => "mysql.user y mysql.db",
        Motor::Postgres => "pg_roles y pg_auth_members",
        Motor::SqlServer => "sys.server_principals y sys.database_principals",
        Motor::Sqlite => "",
    }
}

/// Lo pedido que no está en lo leído tras aplicar, como textos. No se
/// comparan la contraseña, la fecha de caducidad (el servidor la devuelve
/// con otro formato), «Contraseña caducada» (la contraseña nueva la cambia)
/// ni lo informativo.
pub fn sin_aplicar(esperado: &DetalleCuenta, leido: &DetalleCuenta) -> Vec<String> {
    let mut e = esperado.clone();
    let mut leido = leido.clone();
    // «Todas las tablas de un esquema» se lee como un permiso por tabla:
    // se compara solo que ninguna tabla de ese esquema haya quedado sin él.
    let todas: Vec<(String, String)> = e
        .permisos
        .iter()
        .filter_map(|p| match &p.ambito {
            AmbitoPermiso::TodasLasTablas { esquema } => Some((esquema.clone(), p.privilegio.clone())),
            _ => None,
        })
        .collect();
    e.permisos.retain(|p| !matches!(p.ambito, AmbitoPermiso::TodasLasTablas { .. }));
    let de_todas = |p: &Permiso| match &p.ambito {
        AmbitoPermiso::Objeto { esquema: Some(es), .. } => todas.iter().any(|(e2, pr)| e2 == es && pr.eq_ignore_ascii_case(&p.privilegio)),
        _ => false,
    };
    leido.permisos.retain(|p| !de_todas(p));
    e.permisos.retain(|p| !de_todas(p));
    // El mismo objeto con otro tipo (una secuencia de MariaDB elegida como
    // tabla): se toma el tipo leído.
    for p in &mut e.permisos {
        if let Some(q) = leido.permisos.iter().find(|q| mismo_lugar(&q.ambito, &p.ambito)) {
            p.ambito = q.ambito.clone();
        }
    }
    let leido = &leido;
    e.cuenta.caduca = leido.cuenta.caduca.clone();
    e.cuenta.autenticacion = leido.cuenta.autenticacion.clone();
    e.cuenta.de_sistema = leido.cuenta.de_sistema;
    e.cuenta.poner(Atributo::ClaveCaducada, leido.cuenta.tiene(Atributo::ClaveCaducada));
    usuarios::diferencias(leido, &e, None).iter().map(Cambio::texto).collect()
}

/// ¿Es el mismo sitio, sin mirar el tipo de objeto?
fn mismo_lugar(a: &AmbitoPermiso, b: &AmbitoPermiso) -> bool {
    match (a, b) {
        (AmbitoPermiso::Objeto { base: b1, esquema: e1, nombre: n1, .. }, AmbitoPermiso::Objeto { base: b2, esquema: e2, nombre: n2, .. }) => {
            b1 == b2 && e1 == e2 && n1 == n2
        }
        _ => a == b,
    }
}

/// ¿La cuenta lleva equipo? En MySQL y MariaDB, salvo los roles de MariaDB.
fn lleva_host(d: Dialecto, t: TipoCuenta) -> bool {
    usuarios::usa_host(d) && !(d == Dialecto::MariaDb && t != TipoCuenta::Usuario)
}

fn icono_tipo(t: TipoCuenta) -> &'static str {
    match t {
        TipoCuenta::Usuario => "avatar-default-symbolic",
        TipoCuenta::Rol => "system-users-symbolic",
        TipoCuenta::RolFijo => "security-high-symbolic",
        TipoCuenta::Grupo => "network-workgroup-symbolic",
    }
}

fn nombre_tipo(m: Motor, c: &Cuenta) -> &'static str {
    let servidor = usuarios::es_rol_de_servidor(Dialecto::SqlServer, c);
    match (m, c.tipo) {
        (Motor::SqlServer, TipoCuenta::Usuario) if c.autenticacion.as_deref() == Some("DATABASE_USER") => "Usuario de la base",
        (Motor::SqlServer, TipoCuenta::Usuario) => "Inicio de sesión",
        (Motor::SqlServer, TipoCuenta::Rol) if servidor => "Rol de servidor",
        (Motor::SqlServer, TipoCuenta::Rol) => "Rol de la base",
        (Motor::SqlServer, TipoCuenta::RolFijo) if servidor => "Rol fijo de servidor",
        (Motor::SqlServer, TipoCuenta::RolFijo) => "Rol fijo de la base",
        (_, TipoCuenta::Usuario) => "Usuario",
        (_, TipoCuenta::Rol) => "Rol",
        (_, TipoCuenta::RolFijo) => "Rol predefinido",
        (_, TipoCuenta::Grupo) => "Grupo de Windows",
    }
}

/// Pinta una casilla de permiso según su estado.
fn pintar_casilla(b: &gtk::Button, privilegio: &str, estado: Option<EstadoPermiso>, denegar: bool) {
    for c in ["concedido", "delegacion", "denegado"] {
        b.remove_css_class(c);
    }
    let (clase, texto, ayuda) = match estado {
        None => (None, privilegio.to_string(), "Sin permiso"),
        Some(EstadoPermiso::Concedido) => (Some("concedido"), format!("✓ {privilegio}"), "Concedido"),
        Some(EstadoPermiso::ConDelegacion) => (Some("delegacion"), format!("✓ {privilegio} ⇢"), "Concedido y puede dárselo a otros (WITH GRANT OPTION)"),
        Some(EstadoPermiso::Denegado) => (Some("denegado"), format!("✕ {privilegio}"), "Denegado (DENY): gana a lo que le den sus roles"),
    };
    if let Some(c) = clase {
        b.add_css_class(c);
    }
    b.set_label(&texto);
    let ciclo = if denegar { "sin permiso → concedido → con delegación → denegado" } else { "sin permiso → concedido → con delegación" };
    b.set_tooltip_text(Some(&format!("{ayuda}.\nCada pulsación lo cambia: {ciclo}.")));
}

impl PestanaUsuarios {
    fn pendiente(&self) -> bool {
        self.edicion.borrow().as_ref().is_some_and(Edicion::pendiente)
    }

    /// Cambia la edición y actualiza el pie.
    fn cambiar(&self, f: impl FnOnce(&mut Edicion)) {
        if let Some(e) = self.edicion.borrow_mut().as_mut() {
            f(e);
        }
        self.actualizar_pie();
    }

    /// Llama a `seguir` si no hay cambios sin aplicar o si el usuario los
    /// descarta; si no, vuelve a marcar en la lista la cuenta que se edita.
    fn tras_descartar(self: &Rc<Self>, seguir: Rc<dyn Fn()>) {
        if !self.pendiente() {
            seguir();
            return;
        }
        let Some(app) = self.app.upgrade() else { return };
        let cuerpo = widgets::parrafo("La cuenta que está editando tiene cambios sin aplicar. Si sigue, se pierden.", &[]);
        cuerpo.set_max_width_chars(56);
        let yo = Rc::downgrade(self);
        widgets::dialogo(app.ventana.upcast_ref(), "¿Descartar los cambios?", &cuerpo, &[("Seguir editando", "cristal"), ("Descartar", "peligro")], move |r, _| {
            if r == Some(1) {
                seguir();
            } else if let Some(p) = yo.upgrade() {
                p.marcar_en_lista();
            }
            true
        });
    }

    fn refrescar(self: &Rc<Self>) {
        let yo = Rc::downgrade(self);
        self.tras_descartar(Rc::new(move || {
            let Some(p) = yo.upgrade() else { return };
            let sel = p.edicion.borrow().as_ref().filter(|e| !e.nueva).map(|e| e.antes.cuenta.clone());
            *p.edicion.borrow_mut() = None;
            p.construir_editor();
            p.recargar(sel);
        }));
    }

    /// Vuelve a leer las cuentas y, si se da, elige esa.
    fn recargar(self: &Rc<Self>, elegir: Option<Cuenta>) {
        let d = self.c.dialecto();
        let base = self.c.base_trabajo();
        let consultas = match usuarios::consultas_cuentas(d, base.as_deref()) {
            Ok(q) => q,
            Err(e) => {
                self.error_en_lista(&e.to_string());
                return;
            }
        };
        self.pila_lista.set_visible_child_name("cargando");
        let yo = self.clone();
        glib::spawn_future_local(async move {
            let Some(app) = yo.app.upgrade() else { return };
            match leer(&app, &yo.c, &consultas, base).await {
                Ok(conjuntos) => {
                    *yo.cuentas.borrow_mut() = usuarios::cuentas_desde(d, &conjuntos);
                    yo.pintar_lista();
                    if let Some(c) = elegir {
                        let encontrada = yo.cuentas.borrow().iter().find(|x| x.misma(&c)).cloned();
                        if let Some(c) = encontrada {
                            yo.elegir(c, false);
                        }
                    }
                }
                Err(e) => yo.error_en_lista(&format!(
                    "No se pudieron leer las cuentas. Hace falta permiso para consultar {} (por ejemplo, entrar con un usuario administrador).\n\n{e}",
                    tablas_de_cuentas(yo.c.motor())
                )),
            }
            app.actualizar_estado();
        });
    }

    fn error_en_lista(&self, texto: &str) {
        widgets::vaciar(&self.error_lista);
        self.error_lista.append(&widgets::caja_mensaje("caja-error", "dialog-error-symbolic", texto));
        self.pila_lista.set_visible_child_name("error");
    }

    fn pintar_lista(self: &Rc<Self>) {
        let texto = self.buscar.text().trim().to_lowercase();
        let sistema = self.sistema.is_active();
        let m = self.c.motor();
        self.ignorar_seleccion.set(true);
        while let Some(h) = self.lista.first_child() {
            self.lista.remove(&h);
        }
        let mut en_lista = Vec::new();
        for (i, c) in self.cuentas.borrow().iter().enumerate() {
            if (c.de_sistema && !sistema) || (!texto.is_empty() && !usuarios::id_cuenta(c).to_lowercase().contains(&texto)) {
                continue;
            }
            let fila = widgets::hbox(10);
            fila.set_margin_top(4);
            fila.set_margin_bottom(4);
            let icono = widgets::icono(icono_tipo(c.tipo), 16);
            icono.set_tooltip_text(Some(nombre_tipo(m, c)));
            fila.append(&icono);
            let textos = widgets::vbox(1);
            textos.set_hexpand(true);
            let n = widgets::etiqueta(&usuarios::id_cuenta(c), &[]);
            n.set_ellipsize(gtk::pango::EllipsizeMode::End);
            textos.append(&n);
            let mut sub = nombre_tipo(m, c).to_string();
            if c.tipo == TipoCuenta::Usuario && c.tiene(Atributo::Bloqueada) {
                sub.push_str(" · bloqueada");
            }
            if let Some(u) = &c.usuario_en_base {
                sub.push_str(&format!(" · usuario {u}"));
            }
            textos.append(&widgets::etiqueta(&sub, &["tenue", "pequeno"]));
            fila.append(&textos);
            if c.de_sistema {
                fila.append(&widgets::chip("sistema", "gris"));
            }
            self.lista.append(&fila);
            en_lista.push(i);
        }
        let vacia = en_lista.is_empty();
        *self.en_lista.borrow_mut() = en_lista;
        self.pila_lista.set_visible_child_name(if vacia { "vacia" } else { "lista" });
        self.ignorar_seleccion.set(false);
        self.marcar_en_lista();
    }

    /// Marca en la lista la cuenta que se edita (o ninguna).
    fn marcar_en_lista(&self) {
        self.ignorar_seleccion.set(true);
        let fila = self.edicion.borrow().as_ref().filter(|e| !e.nueva).and_then(|e| {
            let cuentas = self.cuentas.borrow();
            self.en_lista.borrow().iter().position(|&i| cuentas.get(i).is_some_and(|c| c.misma(&e.antes.cuenta)))
        });
        match fila.and_then(|f| self.lista.row_at_index(f as i32)) {
            Some(r) => self.lista.select_row(Some(&r)),
            None => self.lista.unselect_all(),
        }
        self.ignorar_seleccion.set(false);
    }

    /// Empieza a editar una cuenta (o una nueva).
    fn elegir(self: &Rc<Self>, cuenta: Cuenta, nueva: bool) {
        let mut e = Edicion::de(cuenta.clone(), nueva);
        e.dialecto = Some(self.c.dialecto());
        *self.edicion.borrow_mut() = Some(e);
        self.marcar_en_lista();
        self.construir_editor();
        if !nueva {
            self.leer_permisos(cuenta);
        }
    }

    fn leer_permisos(self: &Rc<Self>, cuenta: Cuenta) {
        let d = self.c.dialecto();
        let base = self.c.base_trabajo();
        let n = self.lectura.get() + 1;
        self.lectura.set(n);
        let consultas = usuarios::consultas_permisos(d, &cuenta, base.as_deref());
        let yo = self.clone();
        glib::spawn_future_local(async move {
            let Some(app) = yo.app.upgrade() else { return };
            let r = match consultas {
                Ok(q) => leer(&app, &yo.c, &q, base.clone()).await,
                Err(e) => Err(e.to_string()),
            };
            if yo.lectura.get() != n {
                return;
            }
            let mut pendiente_de_comprobar: Option<(DetalleCuenta, DetalleCuenta)> = None;
            {
                let mut e = yo.edicion.borrow_mut();
                let Some(e) = e.as_mut().filter(|e| !e.nueva && e.antes.cuenta.misma(&cuenta)) else { return };
                e.cargando = false;
                match r {
                    Ok(conjuntos) => {
                        let permisos = usuarios::permisos_desde(d, &cuenta, base.as_deref(), &conjuntos);
                        e.ambitos = ambitos_de(&permisos);
                        e.antes.permisos = permisos.clone();
                        e.despues.permisos = permisos;
                        pendiente_de_comprobar = yo.esperado.borrow_mut().take().filter(|x| x.cuenta.misma(&e.antes.cuenta)).map(|x| (x, e.antes.clone()));
                    }
                    Err(x) => e.error_permisos = Some(format!("No se pudieron leer los permisos de la cuenta.\n\n{x}")),
                }
            }
            yo.pintar_permisos();
            yo.actualizar_pie();
            app.actualizar_estado();
            if let Some((esperado, leido)) = pendiente_de_comprobar {
                let faltan = sin_aplicar(&esperado, &leido);
                if !faltan.is_empty() {
                    widgets::informar(
                        app.ventana.upcast_ref(),
                        "El servidor no ha dejado todo como se pidió",
                        &format!(
                            "Las sentencias se ejecutaron sin error, pero al volver a leer la cuenta falta esto:\n\n• {}\n\nPuede deberse a permisos concedidos por otra cuenta, a avisos del servidor o a reglas propias del motor.",
                            faltan.join("\n• ")
                        ),
                    );
                }
            }
        });
    }

    fn descartar_cambios(self: &Rc<Self>) {
        let e = self.edicion.borrow().clone();
        let Some(e) = e else { return };
        if e.nueva {
            *self.edicion.borrow_mut() = None;
            self.construir_editor();
            return;
        }
        let mut limpia = Edicion::de(e.antes.cuenta.clone(), false);
        limpia.dialecto = e.dialecto;
        limpia.antes = e.antes.clone();
        limpia.despues = e.antes.clone();
        limpia.ambitos = ambitos_de(&e.antes.permisos);
        limpia.cargando = e.cargando;
        limpia.error_permisos = e.error_permisos.clone();
        *self.edicion.borrow_mut() = Some(limpia);
        self.construir_editor();
    }

    /// Empieza una cuenta nueva con los datos, roles y permisos de
    /// `cuenta` tal como están en el servidor; solo falta el nombre (y la
    /// contraseña).
    fn duplicar(self: &Rc<Self>, cuenta: Cuenta) {
        let yo = Rc::downgrade(self);
        self.tras_descartar(Rc::new(move || {
            let Some(p) = yo.upgrade() else { return };
            // Si es la que se está viendo y ya tiene los permisos, sirven.
            let leida = p
                .edicion
                .borrow()
                .as_ref()
                .filter(|e| !e.nueva && e.antes.cuenta.misma(&cuenta) && !e.cargando && e.error_permisos.is_none())
                .map(|e| e.antes.clone());
            if let Some(origen) = leida {
                p.empezar_copia(&origen);
                return;
            }
            let d = p.c.dialecto();
            let base = p.c.base_trabajo();
            let consultas = match usuarios::consultas_permisos(d, &cuenta, base.as_deref()) {
                Ok(q) => q,
                Err(e) => {
                    if let Some(app) = p.app.upgrade() {
                        app.avisos.mostrar(&e.to_string(), TipoAviso::Error);
                    }
                    return;
                }
            };
            let n = p.lectura.get() + 1;
            p.lectura.set(n);
            let cuenta = cuenta.clone();
            glib::spawn_future_local(async move {
                let Some(app) = p.app.upgrade() else { return };
                let r = leer(&app, &p.c, &consultas, base.clone()).await;
                if p.lectura.get() != n {
                    return;
                }
                match r {
                    Ok(conjuntos) => {
                        let permisos = usuarios::permisos_desde(d, &cuenta, base.as_deref(), &conjuntos);
                        p.empezar_copia(&DetalleCuenta { cuenta: cuenta.clone(), permisos });
                    }
                    Err(x) => widgets::informar(
                        app.ventana.upcast_ref(),
                        "No se puede duplicar la cuenta",
                        &format!("No se pudieron leer sus permisos.\n\n{x}"),
                    ),
                }
                app.actualizar_estado();
            });
        }));
    }

    fn empezar_copia(self: &Rc<Self>, origen: &DetalleCuenta) {
        let copia = usuarios::duplicado(origen);
        // `antes` como el de una cuenta nueva: sin permisos.
        let mut e = Edicion::de(copia.cuenta.clone(), true);
        e.despues = copia;
        e.ambitos = ambitos_de(&e.despues.permisos);
        e.dialecto = Some(self.c.dialecto());
        e.origen = Some(usuarios::id_cuenta(&origen.cuenta));
        *self.edicion.borrow_mut() = Some(e);
        self.marcar_en_lista();
        self.construir_editor();
    }

    // ───────────────────────────── Editor ─────────────────────────────

    fn construir_editor(self: &Rc<Self>) {
        widgets::vaciar(&self.editor);
        let e = self.edicion.borrow().clone();
        let Some(e) = e else {
            self.editor.append(&widgets::vacio(
                "system-users-symbolic",
                "Elija una cuenta",
                "Elija un usuario o un rol de la lista para ver y cambiar sus datos, sus roles y sus permisos, o cree uno nuevo.",
                None,
            ));
            self.actualizar_pie();
            return;
        };
        let m = self.c.motor();
        let cuenta = &e.despues.cuenta;
        let fija = matches!(cuenta.tipo, TipoCuenta::RolFijo);

        // Título.
        let titulo = widgets::hbox(10);
        titulo.append(&widgets::insignia(icono_tipo(cuenta.tipo), false));
        let textos = widgets::vbox(2);
        let nombre_titulo = if e.nueva {
            let n = if cuenta.tipo == TipoCuenta::Usuario { "Usuario nuevo" } else { "Rol nuevo" };
            match &e.origen {
                Some(o) => format!("{n}, copia de {o}"),
                None => n.to_string(),
            }
        } else {
            usuarios::id_cuenta(&e.antes.cuenta)
        };
        textos.append(&widgets::etiqueta(&nombre_titulo, &["grande"]));
        let mut sub = nombre_tipo(m, cuenta).to_string();
        if let Some(a) = &cuenta.autenticacion {
            sub.push_str(&format!(" · {a}"));
        }
        if cuenta.de_sistema {
            sub.push_str(" · cuenta del sistema");
        }
        textos.append(&widgets::etiqueta(&sub, &["dim", "pequeno"]));
        titulo.append(&textos);
        self.editor.append(&titulo);
        if fija {
            self.editor.append(&widgets::caja_mensaje(
                "caja-info",
                "dialog-information-symbolic",
                "Es un rol predefinido del servidor: no se crea, se renombra ni se borra. Para dárselo a alguien, márquelo en «Roles» de esa cuenta.",
            ));
        }
        if cuenta.de_sistema && !fija {
            self.editor.append(&widgets::caja_mensaje(
                "aviso-importante",
                "dialog-warning-symbolic",
                "Es una cuenta interna del servidor. Cambiarla puede impedir que el servidor o sus herramientas funcionen.",
            ));
        }

        self.editor.append(&self.seccion_datos(&e));
        if !fija {
            self.editor.append(&self.seccion_roles(&e));
        }
        // Permisos.
        let t = widgets::tarjeta(10);
        let cab = widgets::hbox(8);
        let tt = widgets::etiqueta("Permisos", &["titulo-tarjeta"]);
        tt.set_hexpand(true);
        cab.append(&tt);
        let anadir = widgets::boton("Añadir permisos sobre…", Some("list-add-symbolic"), "cristal");
        anadir.add_css_class("compacto");
        let yo = Rc::downgrade(self);
        anadir.connect_clicked(move |_| {
            if let Some(p) = yo.upgrade() {
                p.elegir_ambito();
            }
        });
        cab.append(&anadir);
        t.append(&cab);
        let caja = widgets::vbox(10);
        t.append(&caja);
        *self.caja_permisos.borrow_mut() = caja;
        self.editor.append(&t);
        self.pintar_permisos();
        self.actualizar_pie();
    }

    fn seccion_datos(self: &Rc<Self>, e: &Edicion) -> gtk::Box {
        let d = self.c.dialecto();
        let m = self.c.motor();
        let cuenta = &e.despues.cuenta;
        let t = widgets::tarjeta(10);
        let cab = widgets::hbox(8);
        let tt = widgets::etiqueta("Datos", &["titulo-tarjeta"]);
        tt.set_hexpand(true);
        cab.append(&tt);
        if !e.nueva && usuarios::se_puede_duplicar(&e.antes.cuenta) {
            let b = widgets::boton("Duplicar…", Some("edit-copy-symbolic"), "cristal");
            b.add_css_class("compacto");
            b.set_tooltip_text(Some("Cuenta nueva con los mismos datos, roles y permisos (tal como están en el servidor), con otro nombre"));
            let yo = Rc::downgrade(self);
            let origen = e.antes.cuenta.clone();
            b.connect_clicked(move |_| {
                if let Some(p) = yo.upgrade() {
                    p.duplicar(origen.clone());
                }
            });
            cab.append(&b);
        }
        t.append(&cab);
        if let Some(o) = &e.origen {
            t.append(&widgets::parrafo(
                &format!("Lleva los roles y permisos de {o}. Escriba el nombre{} y revíselo antes de aplicar.", if cuenta.tipo == TipoCuenta::Usuario { " y la contraseña" } else { "" }),
                &["tenue", "pequeno"],
            ));
        }

        // Nombre y equipo.
        let fila = widgets::hbox(12);
        let nombre = widgets::entrada(&cuenta.nombre, if cuenta.tipo == TipoCuenta::Usuario { "nombre_del_usuario" } else { "nombre_del_rol" });
        nombre.set_hexpand(true);
        nombre.set_sensitive(!matches!(cuenta.tipo, TipoCuenta::RolFijo | TipoCuenta::Grupo) || e.nueva);
        let yo = Rc::downgrade(self);
        nombre.connect_changed(move |x| {
            if let Some(p) = yo.upgrade() {
                let t = x.text().to_string();
                p.cambiar(|e| e.despues.cuenta.nombre = t);
            }
        });
        let campo_nombre = widgets::campo("Nombre", &nombre);
        campo_nombre.set_hexpand(true);
        fila.append(&campo_nombre);
        if lleva_host(d, cuenta.tipo) {
            let caja_host = widgets::hbox(4);
            let host = widgets::entrada(cuenta.host.as_deref().unwrap_or("%"), "%");
            host.set_width_chars(16);
            host.add_css_class("monoespacio");
            let yo = Rc::downgrade(self);
            host.connect_changed(move |x| {
                if let Some(p) = yo.upgrade() {
                    let t = x.text().trim().to_string();
                    p.cambiar(|e| e.despues.cuenta.host = Some(t));
                }
            });
            let sugerencias = [
                ("% (desde cualquier equipo)", "%"),
                ("localhost (solo desde el propio servidor)", "localhost"),
                ("127.0.0.1 (solo por TCP local)", "127.0.0.1"),
                ("192.168.1.% (una red local)", "192.168.1.%"),
            ]
            .into_iter()
            .map(|(texto, valor)| {
                let h = host.clone();
                (texto.to_string(), "", Rc::new(move || h.set_text(valor)) as Rc<dyn Fn()>)
            })
            .collect();
            caja_host.append(&host);
            caja_host.append(&widgets::boton_menu("pan-down-symbolic", None, "Equipos habituales", sugerencias));
            caja_host.set_sensitive(cuenta.tipo == TipoCuenta::Usuario || e.nueva);
            fila.append(&widgets::campo("Equipo desde el que entra", &caja_host));
        }
        t.append(&fila);

        // Contraseña.
        if cuenta.tipo == TipoCuenta::Usuario {
            let fila = widgets::hbox(12);
            fila.set_homogeneous(true);
            let clave = gtk::PasswordEntry::new();
            clave.set_show_peek_icon(true);
            clave.set_text(&e.clave);
            let clave2 = gtk::PasswordEntry::new();
            clave2.set_show_peek_icon(true);
            clave2.set_text(&e.clave2);
            let yo = Rc::downgrade(self);
            clave.connect_changed(move |x| {
                if let Some(p) = yo.upgrade() {
                    let t = x.text().to_string();
                    p.cambiar(|e| e.clave = t);
                }
            });
            let yo = Rc::downgrade(self);
            clave2.connect_changed(move |x| {
                if let Some(p) = yo.upgrade() {
                    let t = x.text().to_string();
                    p.cambiar(|e| e.clave2 = t);
                }
            });
            fila.append(&widgets::campo(if e.nueva { "Contraseña" } else { "Contraseña nueva" }, &clave));
            fila.append(&widgets::campo("Repetir la contraseña", &clave2));
            t.append(&fila);
            let nota = if e.nueva {
                "Las contraseñas no se guardan en el historial: allí aparecen tapadas."
            } else {
                "Déjela vacía para no cambiarla. Las contraseñas no se guardan en el historial: allí aparecen tapadas."
            };
            t.append(&widgets::parrafo(nota, &["tenue", "pequeno"]));
        }

        // Atributos.
        for info in usuarios::atributos(d) {
            if info.solo_usuarios && cuenta.tipo != TipoCuenta::Usuario {
                continue;
            }
            let s = gtk::Switch::new();
            s.set_active(cuenta.tiene(info.atributo));
            let a = info.atributo;
            let yo = Rc::downgrade(self);
            s.connect_active_notify(move |x| {
                if let Some(p) = yo.upgrade() {
                    let si = x.is_active();
                    p.cambiar(|e| e.despues.cuenta.poner(a, si));
                }
            });
            t.append(&widgets::fila_ajuste(info.etiqueta, info.explicacion, &s));
        }

        // Límite de conexiones.
        if matches!(m, Motor::MySql | Motor::MariaDb | Motor::Postgres) && cuenta.tipo != TipoCuenta::RolFijo {
            let s = gtk::SpinButton::with_range(0.0, 1_000_000.0, 1.0);
            s.set_value(cuenta.limite_conexiones.filter(|n| *n > 0).unwrap_or(0) as f64);
            let yo = Rc::downgrade(self);
            s.connect_value_changed(move |x| {
                if let Some(p) = yo.upgrade() {
                    let v = x.value_as_int();
                    p.cambiar(|e| {
                        // Sin límite se queda como lo leyó el servidor.
                        let antes = e.antes.cuenta.limite_conexiones;
                        e.despues.cuenta.limite_conexiones = if v > 0 { Some(i64::from(v)) } else if antes.is_some_and(|n| n <= 0) { antes } else { None };
                    });
                }
            });
            t.append(&widgets::fila_ajuste("Límite de conexiones", "Conexiones abiertas a la vez como mucho; 0 = sin límite.", &s));
        }

        // Caducidad de la contraseña (PostgreSQL).
        if m == Motor::Postgres && cuenta.tipo != TipoCuenta::RolFijo {
            let v = widgets::entrada(cuenta.caduca.as_deref().unwrap_or(""), "AAAA-MM-DD (vacío = siempre)");
            v.set_width_chars(24);
            let yo = Rc::downgrade(self);
            v.connect_changed(move |x| {
                if let Some(p) = yo.upgrade() {
                    let t = x.text().trim().to_string();
                    p.cambiar(|e| e.despues.cuenta.caduca = if t.is_empty() { None } else { Some(t) });
                }
            });
            t.append(&widgets::fila_ajuste("Válida hasta", "Fecha a partir de la cual la contraseña deja de valer (VALID UNTIL).", &v));
        }

        // Usuario en la base de trabajo (SQL Server).
        if m == Motor::SqlServer && matches!(cuenta.tipo, TipoCuenta::Usuario | TipoCuenta::Grupo) {
            let base = self.c.base_trabajo().unwrap_or_else(|| "de trabajo".into());
            let caja = widgets::hbox(8);
            let u = widgets::entrada(cuenta.usuario_en_base.as_deref().unwrap_or(&cuenta.nombre), "nombre del usuario");
            u.set_width_chars(20);
            // El nombre de un usuario que ya existe no se cambia aquí.
            u.set_sensitive(e.antes.cuenta.usuario_en_base.is_none() || e.nueva);
            // En una cuenta nueva, el usuario de la base sigue al nombre
            // mientras no se escriba otro.
            if e.nueva {
                let anterior = Rc::new(RefCell::new(cuenta.nombre.clone()));
                let u2 = u.clone();
                nombre.connect_changed(move |x| {
                    let t = x.text().to_string();
                    if u2.text().trim() == anterior.borrow().trim() {
                        u2.set_text(&t);
                    }
                    *anterior.borrow_mut() = t;
                });
            }
            let s = gtk::Switch::new();
            s.set_active(cuenta.usuario_en_base.is_some());
            caja.append(&u);
            caja.append(&s);
            let (yo, u2) = (Rc::downgrade(self), u.clone());
            s.connect_active_notify(move |x| {
                if let Some(p) = yo.upgrade() {
                    let si = x.is_active();
                    let mut nombre = u2.text().trim().to_string();
                    p.cambiar(|e| {
                        if nombre.is_empty() {
                            nombre = e.despues.cuenta.nombre.clone();
                        }
                        // Si ya existía, se conserva su nombre.
                        e.despues.cuenta.usuario_en_base = si.then(|| e.antes.cuenta.usuario_en_base.clone().unwrap_or(nombre));
                    });
                    // Los roles de la base dependen de que exista el usuario.
                    p.construir_editor();
                }
            });
            let (yo, s2) = (Rc::downgrade(self), s.clone());
            u.connect_changed(move |x| {
                if let Some(p) = yo.upgrade()
                    && s2.is_active()
                {
                    let t = x.text().trim().to_string();
                    p.cambiar(|e| {
                        if e.antes.cuenta.usuario_en_base.is_none() || e.nueva {
                            e.despues.cuenta.usuario_en_base = Some(t);
                        }
                    });
                }
            });
            t.append(&widgets::fila_ajuste(
                &format!("Usuario en la base «{base}»"),
                "Sin usuario en la base, el inicio de sesión no puede entrar en ella ni tener permisos ni roles allí.",
                &caja,
            ));
        }
        t
    }

    fn seccion_roles(self: &Rc<Self>, e: &Edicion) -> gtk::Box {
        let m = self.c.motor();
        let cuenta = &e.despues.cuenta;
        let sistema = self.sistema.is_active();
        let t = widgets::tarjeta(10);
        t.append(&widgets::etiqueta("Roles", &["titulo-tarjeta"]));
        let cuentas = self.cuentas.borrow();
        let ofrecer = |r: &&Cuenta, lista: &[String]| !r.misma(&e.antes.cuenta) && (sistema || !r.de_sistema || r.tipo == TipoCuenta::RolFijo || es_miembro(lista, r));
        // En SQL Server, los roles de servidor van en `miembro_de` y los de la
        // base de trabajo, en `roles_base`.
        let grupos: Vec<(Option<String>, Vec<Cuenta>, bool)> = if m == Motor::SqlServer {
            let d = self.c.dialecto();
            let servidor: Vec<Cuenta> = cuentas.iter().filter(|r| usuarios::es_rol_de_servidor(d, r)).filter(|r| ofrecer(r, &cuenta.miembro_de)).cloned().collect();
            let base: Vec<Cuenta> = cuentas.iter().filter(|r| usuarios::es_rol_de_base(d, r)).filter(|r| ofrecer(r, &cuenta.roles_base)).cloned().collect();
            // Según lo que es la propia cuenta: un rol de servidor solo puede
            // ser miembro de roles de servidor; un rol o usuario de la base,
            // de roles de la base; un inicio de sesión, de los dos.
            let es_de_servidor = usuarios::es_rol_de_servidor(d, cuenta);
            let es_de_base = usuarios::es_rol_de_base(d, cuenta) || cuenta.autenticacion.as_deref() == Some("DATABASE_USER");
            let mut v = Vec::new();
            if !es_de_base {
                v.push((Some("Roles de servidor".to_string()), servidor, false));
            }
            if !es_de_servidor {
                let b = self.c.base_trabajo().map(|b| format!("Roles de la base «{b}»")).unwrap_or_else(|| "Roles de la base".into());
                v.push((Some(b), base, true));
            }
            v
        } else {
            let todos = cuentas.iter().filter(|r| matches!(r.tipo, TipoCuenta::Rol | TipoCuenta::RolFijo)).filter(|r| ofrecer(r, &cuenta.miembro_de)).cloned().collect();
            vec![(None, todos, false)]
        };
        drop(cuentas);
        for (titulo, roles, de_base) in grupos {
            if let Some(tt) = titulo {
                t.append(&widgets::etiqueta(&tt, &["etiqueta-seccion"]));
            }
            // Un rol de la base solo se da a quien tiene usuario en ella (un
            // rol de la base es él mismo de la base).
            let sin_usuario = de_base && !usuarios::tiene_principal_de_base(cuenta);
            if sin_usuario {
                t.append(&widgets::parrafo("Active «Usuario en la base» para darle roles de la base.", &["tenue", "pequeno"]));
                continue;
            }
            if roles.is_empty() {
                t.append(&widgets::etiqueta("No hay roles que ofrecer.", &["tenue", "pequeno"]));
                continue;
            }
            let flujo = gtk::FlowBox::new();
            flujo.set_selection_mode(gtk::SelectionMode::None);
            flujo.set_max_children_per_line(6);
            flujo.set_column_spacing(12);
            flujo.set_row_spacing(2);
            flujo.set_homogeneous(true);
            for r in roles {
                let lista = if de_base { &cuenta.roles_base } else { &cuenta.miembro_de };
                let b = gtk::CheckButton::with_label(&usuarios::id_cuenta(&r));
                b.set_active(es_miembro(lista, &r));
                b.set_tooltip_text(Some(nombre_tipo(m, &r)));
                let yo = Rc::downgrade(self);
                b.connect_toggled(move |x| {
                    if let Some(p) = yo.upgrade() {
                        let si = x.is_active();
                        p.cambiar(|e| {
                            let l = if de_base { &mut e.despues.cuenta.roles_base } else { &mut e.despues.cuenta.miembro_de };
                            poner_miembro(l, &r, si);
                        });
                    }
                });
                flujo.insert(&b, -1);
            }
            t.append(&flujo);
        }
        if m == Motor::Postgres && cuenta.tipo == TipoCuenta::Usuario && !cuenta.tiene(Atributo::Heredar) && usuarios::atributos(self.c.dialecto()).iter().any(|i| i.atributo == Atributo::Heredar) {
            t.append(&widgets::parrafo("Sin «Heredar», los permisos de sus roles solo valen tras SET ROLE.", &["tenue", "pequeno"]));
        }
        t
    }

    fn pintar_permisos(self: &Rc<Self>) {
        let caja = self.caja_permisos.borrow().clone();
        widgets::vaciar(&caja);
        let d = self.c.dialecto();
        let e = self.edicion.borrow().clone();
        let Some(e) = e else { return };
        if e.cargando {
            let f = widgets::hbox(8);
            f.append(&widgets::rueda());
            f.append(&widgets::etiqueta("Leyendo los permisos…", &["dim"]));
            caja.append(&f);
            return;
        }
        if let Some(x) = &e.error_permisos {
            caja.append(&widgets::caja_mensaje("caja-error", "dialog-error-symbolic", x));
            return;
        }
        if e.ambitos.is_empty() {
            let texto = if e.nueva {
                "Todavía sin permisos. Añádalos con «Añadir permisos sobre…» o dele roles."
            } else {
                "No tiene permisos propios (puede tener los de sus roles). Añádalos con «Añadir permisos sobre…»."
            };
            caja.append(&widgets::parrafo(texto, &["tenue"]));
        }
        let denegar = usuarios::admite_denegar(d);
        for a in &e.ambitos {
            caja.append(&self.fila_ambito(a, &e.despues.permisos, denegar));
        }
        let leyenda = if denegar {
            "Pulse un privilegio para cambiarlo: ✓ concedido, ✓ ⇢ además puede darlo a otros, ✕ denegado."
        } else {
            "Pulse un privilegio para cambiarlo: ✓ concedido, ✓ ⇢ además puede darlo a otros."
        };
        caja.append(&widgets::parrafo(leyenda, &["tenue", "pequeno"]));
    }

    fn fila_ambito(self: &Rc<Self>, a: &AmbitoPermiso, permisos: &[Permiso], denegar: bool) -> gtk::Box {
        let d = self.c.dialecto();
        let fila = widgets::vbox(6);
        fila.add_css_class("fila-permisos");
        let cab = widgets::hbox(4);
        let titulo = widgets::etiqueta(&a.texto(), &["acento"]);
        titulo.set_hexpand(true);
        titulo.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        cab.append(&titulo);
        let disponibles = privilegios_de(d, a, permisos);
        for (texto, atajo) in [("Solo lectura", Atajo::SoloLectura), ("Lectura y escritura", Atajo::LecturaEscritura), ("Todo", Atajo::Todo), ("Nada", Atajo::Nada)] {
            let b = widgets::boton(texto, None, "plano");
            b.add_css_class("pequeno");
            b.set_sensitive(!disponibles.is_empty());
            let (yo, a, disp) = (Rc::downgrade(self), a.clone(), disponibles.clone());
            b.connect_clicked(move |_| {
                if let Some(p) = yo.upgrade() {
                    p.cambiar(|e| aplicar_atajo(&mut e.despues.permisos, &a, &disp, atajo));
                    p.pintar_permisos();
                }
            });
            cab.append(&b);
        }
        fila.append(&cab);
        if !disponibles.is_empty() {
            let flujo = gtk::FlowBox::new();
            flujo.set_selection_mode(gtk::SelectionMode::None);
            flujo.set_max_children_per_line(30);
            flujo.set_column_spacing(6);
            flujo.set_row_spacing(6);
            for pr in disponibles {
                let b = gtk::Button::new();
                b.add_css_class("permiso");
                pintar_casilla(&b, &pr, estado_de(permisos, a, &pr), denegar);
                let (yo, a) = (Rc::downgrade(self), a.clone());
                b.connect_clicked(move |b| {
                    let Some(p) = yo.upgrade() else { return };
                    let d = p.c.dialecto();
                    let mut nuevo = None;
                    p.cambiar(|e| {
                        nuevo = siguiente_estado(estado_de(&e.despues.permisos, &a, &pr), denegar);
                        poner_estado(&mut e.despues.permisos, &a, &pr, nuevo);
                        // En MySQL y MariaDB la delegación es de todo el nivel:
                        // las demás casillas de la fila cambian con esta.
                        let antes = e.antes.clone();
                        usuarios::ajustar_delegacion(d, &antes, &mut e.despues);
                    });
                    if usuarios::delegacion_por_ambito(d) {
                        p.pintar_permisos();
                    } else {
                        pintar_casilla(b, &pr, nuevo, denegar);
                    }
                });
                flujo.insert(&b, -1);
            }
            fila.append(&flujo);
        } else {
            fila.append(&widgets::etiqueta("El servidor no ofrece privilegios para esto.", &["tenue", "pequeno"]));
        }
        // Permisos por columnas: se enseñan, pero no se editan aquí.
        for p in permisos.iter().filter(|p| p.ambito == *a && !p.columnas.is_empty()) {
            let estado = match p.estado {
                EstadoPermiso::Concedido => "",
                EstadoPermiso::ConDelegacion => " (puede darlo a otros)",
                EstadoPermiso::Denegado => " (denegado)",
            };
            let l = widgets::etiqueta(&format!("{}{estado}: solo columnas {}", p.privilegio, p.columnas.join(", ")), &["dim", "pequeno", "monoespacio"]);
            l.set_tooltip_text(Some("Permiso sobre columnas sueltas: se muestra, pero se cambia desde el editor SQL."));
            l.set_wrap(true);
            fila.append(&l);
        }
        fila
    }

    fn actualizar_pie(&self) {
        let e = self.edicion.borrow();
        let Some(e) = e.as_ref() else {
            self.resumen.set_text("");
            for b in [&self.ver_sql, &self.descartar, &self.aplicar, &self.borrar] {
                b.set_sensitive(false);
            }
            return;
        };
        let cambios = e.cambios();
        let texto = if !e.pendiente() {
            if e.nueva { "Escriba el nombre de la cuenta nueva.".to_string() } else { "Sin cambios pendientes.".to_string() }
        } else {
            let mut v: Vec<String> = cambios.iter().take(4).map(Cambio::texto).collect();
            if cambios.len() > 4 {
                v.push(format!("y {} más", cambios.len() - 4));
            }
            format!("{} · {}", crate::formato::plural(cambios.len() as u64, "cambio", "cambios"), v.join(" · "))
        };
        self.resumen.set_text(&texto);
        self.resumen.set_tooltip_text(Some(&cambios.iter().map(Cambio::texto).collect::<Vec<_>>().join("\n")));
        let hay = e.pendiente() && !e.cargando;
        self.ver_sql.set_sensitive(hay);
        self.aplicar.set_sensitive(hay);
        self.descartar.set_sensitive(e.pendiente());
        self.borrar.set_sensitive(!e.nueva && !matches!(e.antes.cuenta.tipo, TipoCuenta::RolFijo));
    }

    // ───────────────────────────── SQL y aplicar ─────────────────────────────

    /// SQL de los cambios: (el que se ejecuta, el que se enseña con las
    /// contraseñas tapadas).
    fn guion(&self) -> Result<(String, String), String> {
        let e = self.edicion.borrow();
        let Some(e) = e.as_ref() else { return Err("No hay ninguna cuenta elegida".into()) };
        let d = self.c.dialecto();
        let cambios = e.cambios();
        let real = usuarios::sql_cambios(d, &cambios).map_err(|x| x.to_string())?;
        let visible = usuarios::sql_cambios(d, &enmascarar(&cambios)).map_err(|x| x.to_string())?;
        Ok((real, visible))
    }

    fn vista_sql(texto: &str) -> gtk::ScrolledWindow {
        let tv = gtk::TextView::new();
        tv.set_editable(false);
        tv.set_monospace(true);
        tv.set_wrap_mode(gtk::WrapMode::WordChar);
        tv.buffer().set_text(texto);
        let s = gtk::ScrolledWindow::new();
        s.set_child(Some(&tv));
        s.set_min_content_height(200);
        s.set_min_content_width(620);
        s
    }

    fn mostrar_sql(&self) {
        let Some(app) = self.app.upgrade() else { return };
        match self.guion() {
            Ok((_, visible)) => {
                let cuerpo = widgets::vbox(10);
                cuerpo.append(&Self::vista_sql(&visible));
                cuerpo.append(&widgets::parrafo("Las contraseñas aparecen tapadas.", &["tenue", "pequeno"]));
                let v2 = visible.clone();
                let ventana = app.ventana.clone();
                widgets::dialogo(app.ventana.upcast_ref(), "SQL de los cambios", &cuerpo, &[("Copiar", "cristal"), ("Cerrar", "principal")], move |r, _| {
                    if r == Some(0) {
                        widgets::copiar(&ventana, &v2);
                        return false;
                    }
                    true
                });
            }
            Err(x) => widgets::informar(app.ventana.upcast_ref(), "No se puede generar el SQL", &x),
        }
    }

    fn confirmar_aplicar(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let d = self.c.dialecto();
        let (nombre, validez) = {
            let e = self.edicion.borrow();
            let Some(e) = e.as_ref() else { return };
            (e.despues.cuenta.nombre.clone(), e.validar(d))
        };
        if let Err(x) = validez {
            app.avisos.mostrar(&x, TipoAviso::Error);
            return;
        }
        let (sql, visible) = match self.guion() {
            Ok(s) => s,
            Err(x) => {
                widgets::informar(app.ventana.upcast_ref(), "No se puede hacer este cambio", &x);
                return;
            }
        };
        if sql.trim().is_empty() {
            app.avisos.mostrar("No hay cambios", TipoAviso::Info);
            return;
        }
        let cuerpo = widgets::vbox(12);
        let fila = widgets::hbox(8);
        fila.append(&crate::iconos::motor(self.c.motor(), 20));
        fila.append(&widgets::etiqueta(&self.c.descripcion(), &["titulo-tarjeta"]));
        if self.c.perfil.entorno != Entorno::Ninguno {
            fila.append(&widgets::chip_entorno(self.c.perfil.entorno));
        }
        cuerpo.append(&fila);
        cuerpo.append(&widgets::caja_mensaje(
            "aviso-importante",
            "dialog-warning-symbolic",
            "Los cambios de cuentas y permisos se aplican al momento en el servidor y no se deshacen con una transacción. Revise el SQL antes de seguir.",
        ));
        cuerpo.append(&Self::vista_sql(&visible));
        let produccion = self.c.perfil.entorno == Entorno::Produccion;
        let entrada = gtk::Entry::new();
        if produccion {
            cuerpo.append(&widgets::parrafo(&format!("La conexión es de producción. Escriba «{nombre}» para confirmar."), &["error-texto"]));
            cuerpo.append(&entrada);
        }
        let yo = Rc::downgrade(self);
        widgets::dialogo(app.ventana.upcast_ref(), "Aplicar los cambios", &cuerpo, &[("Cancelar", "cristal"), ("Aplicar", "principal")], move |r, _| {
            if r != Some(1) {
                return true;
            }
            if produccion && entrada.text().trim() != nombre {
                entrada.add_css_class("error");
                return false;
            }
            if let Some(p) = yo.upgrade() {
                p.ejecutar(sql.clone(), "Cambios aplicados");
            }
            true
        });
    }

    fn confirmar_borrar(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let d = self.c.dialecto();
        let cuenta = {
            let e = self.edicion.borrow();
            match e.as_ref() {
                Some(e) if !e.nueva => e.antes.cuenta.clone(),
                _ => return,
            }
        };
        let sql = match usuarios::sql_cambios(d, &[Cambio::Borrar(cuenta.clone())]) {
            Ok(s) => s,
            Err(x) => {
                widgets::informar(app.ventana.upcast_ref(), "No se puede borrar la cuenta", &x.to_string());
                return;
            }
        };
        let id = usuarios::id_cuenta(&cuenta);
        let cuerpo = widgets::vbox(12);
        cuerpo.append(&widgets::caja_mensaje(
            "caja-error",
            "dialog-warning-symbolic",
            &format!("Se borra «{id}» con todos sus permisos. Quien la use no podrá volver a entrar. No se puede deshacer."),
        ));
        let codigo = widgets::etiqueta(sql.trim(), &["monoespacio"]);
        codigo.set_selectable(true);
        codigo.set_wrap(true);
        cuerpo.append(&codigo);
        cuerpo.append(&widgets::parrafo(&format!("Escriba «{}» para confirmar.", cuenta.nombre), &[]));
        let entrada = gtk::Entry::new();
        cuerpo.append(&entrada);
        let yo = Rc::downgrade(self);
        let nombre = cuenta.nombre.clone();
        widgets::dialogo(app.ventana.upcast_ref(), &format!("Borrar «{id}»"), &cuerpo, &[("Cancelar", "cristal"), ("Borrar", "peligro")], move |r, _| {
            if r != Some(1) {
                return true;
            }
            if entrada.text().trim() != nombre {
                entrada.add_css_class("error");
                return false;
            }
            if let Some(p) = yo.upgrade() {
                *p.edicion.borrow_mut() = None;
                p.construir_editor();
                p.ejecutar(sql.clone(), "Cuenta borrada");
            }
            true
        });
    }

    /// Ejecuta el SQL en la base de trabajo y vuelve a leer las cuentas
    /// (eligiendo de nuevo la que se editaba).
    fn ejecutar(self: &Rc<Self>, sql: String, hecho: &'static str) {
        let elegir = self.edicion.borrow().as_ref().map(|e| e.despues.cuenta.clone());
        // Lo pedido, con la delegación como la deja el servidor.
        *self.esperado.borrow_mut() = self.edicion.borrow().as_ref().filter(|_| hecho != "Cuenta borrada").map(|e| {
            let mut x = e.despues.clone();
            usuarios::ajustar_delegacion(self.c.dialecto(), &e.antes, &mut x);
            x
        });
        let yo = self.clone();
        glib::spawn_future_local(async move {
            let Some(app) = yo.app.upgrade() else { return };
            let base = yo.c.base_trabajo();
            let r = crate::pantallas::ejecutar_interno(&app, &yo.c, &sql, true, Some(0), base.clone()).await;
            // Si el script cambió el modo de MySQL para las contraseñas con
            // `\` y se paró antes del final, se deja como estaba.
            if sql.starts_with("SET @dbc_modo") && !matches!(&r, Ok(x) if x.errores.is_empty()) {
                let _ = crate::pantallas::ejecutar_interno(&app, &yo.c, "SET SESSION sql_mode = @dbc_modo", true, Some(0), base).await;
            }
            match r {
                Ok(r) if r.errores.is_empty() => app.avisos.mostrar(hecho, TipoAviso::Ok),
                Ok(r) => widgets::informar(
                    app.ventana.upcast_ref(),
                    "No se pudieron aplicar todos los cambios",
                    &format!("{}\n\nLas sentencias anteriores al error sí se han aplicado: la cuenta se vuelve a leer tal como ha quedado.", r.errores.join("\n")),
                ),
                Err(e) => app.mostrar_error_motor("No se pudieron aplicar los cambios", &e, Some(&yo.c)),
            }
            *yo.edicion.borrow_mut() = None;
            yo.construir_editor();
            yo.recargar(elegir);
            app.actualizar_estado();
        });
    }

    // ───────────────────────────── Añadir permisos ─────────────────────────────

    fn elegir_ambito(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let d = self.c.dialecto();
        let m = self.c.motor();
        let base = self.c.base_trabajo();
        let mut clases: Vec<(&str, Clase)> = Vec::new();
        if !usuarios::privilegios(d, &AmbitoPermiso::Servidor).is_empty() {
            clases.push(("Todo el servidor", Clase::Servidor));
        }
        clases.push((if m == Motor::SqlServer { "La base de trabajo" } else { "Una base de datos" }, Clase::Base));
        if matches!(m, Motor::Postgres | Motor::SqlServer) {
            clases.push(("Un esquema", Clase::Esquema));
        }
        if m == Motor::Postgres {
            clases.push(("Todas las tablas de un esquema", Clase::TodasLasTablas));
        }
        clases.push(("Una tabla o vista", Clase::Objeto));
        let nombres: Vec<&str> = clases.iter().map(|c| c.0).collect();
        let tipo = widgets::desplegable(&nombres, 0);
        let modelo = gtk::StringList::new(&[]);
        let destino = gtk::DropDown::new(Some(modelo.clone()), Some(gtk::PropertyExpression::new(gtk::StringObject::static_type(), None::<&gtk::Expression>, "string")));
        destino.set_enable_search(true);
        let aviso = widgets::etiqueta("", &["tenue", "pequeno"]);
        let cuerpo = widgets::vbox(12);
        cuerpo.set_width_request(460);
        cuerpo.append(&widgets::campo("Sobre qué", &tipo));
        cuerpo.append(&widgets::campo("Cuál", &destino));
        cuerpo.append(&aviso);

        let opciones: Rc<RefCell<Vec<AmbitoPermiso>>> = Rc::new(RefCell::new(Vec::new()));
        let bases: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let cat = self.c.catalogo_de(base.as_deref());
        let rellenar: Rc<dyn Fn()> = {
            let (tipo, destino, modelo, aviso, opciones, bases, base) = (tipo.clone(), destino.clone(), modelo.clone(), aviso.clone(), opciones.clone(), bases.clone(), base.clone());
            let clases: Vec<Clase> = clases.iter().map(|c| c.1).collect();
            Rc::new(move || {
                let clase = clases.get(tipo.selected() as usize).copied().unwrap_or(Clase::Objeto);
                let v = opciones_de(clase, m, base.as_deref(), &bases.borrow(), &cat);
                let textos: Vec<String> = v.iter().map(AmbitoPermiso::texto).collect();
                let refs: Vec<&str> = textos.iter().map(String::as_str).collect();
                modelo.splice(0, modelo.n_items(), &refs);
                destino.set_selected(0);
                destino.set_sensitive(v.len() > 1);
                aviso.set_text(match (v.is_empty(), clase) {
                    (true, Clase::Base) => "No hay bases que ofrecer (todavía se están leyendo o no tiene permiso para verlas).",
                    (true, _) => "No hay nada que ofrecer: el catálogo de la base todavía se está leyendo o está vacío.",
                    _ => "",
                });
                *opciones.borrow_mut() = v;
            })
        };
        {
            let r = rellenar.clone();
            tipo.connect_selected_notify(move |_| r());
        }
        rellenar();
        if m != Motor::SqlServer {
            let (b2, r) = (bases.clone(), rellenar.clone());
            app.con_bases(&self.c, move |l| {
                *b2.borrow_mut() = l.to_vec();
                r();
            });
        }
        let yo = Rc::downgrade(self);
        let _ = &rellenar;
        widgets::dialogo(app.ventana.upcast_ref(), "Añadir permisos sobre…", &cuerpo, &[("Cancelar", "cristal"), ("Añadir", "principal")], move |r, _| {
            if r != Some(1) {
                return true;
            }
            let Some(a) = opciones.borrow().get(destino.selected() as usize).cloned() else {
                destino.add_css_class("error");
                return false;
            };
            if let Some(p) = yo.upgrade() {
                p.cambiar(|e| {
                    // El mismo objeto ya en la tabla (quizá con otro tipo:
                    // una secuencia de MariaDB llega del catálogo como tabla).
                    if !e.ambitos.iter().any(|x| mismo_lugar(x, &a)) {
                        e.ambitos.push(a);
                    }
                });
                p.pintar_permisos();
            }
            true
        });
    }
}

impl Pestana for PestanaUsuarios {
    fn raiz(&self) -> gtk::Widget {
        self.raiz.clone().upcast()
    }
    fn titulo(&self) -> String {
        format!("Usuarios · {}", self.c.perfil.nombre)
    }
    fn icono(&self) -> &'static str {
        "system-users-symbolic"
    }
    fn conexion(&self) -> Option<IdConexion> {
        Some(self.c.id)
    }
    fn accion(&self, nombre: &str) -> bool {
        if nombre != "refrescar" || !usuarios::admite(self.c.dialecto()) {
            return false;
        }
        let Some(app) = self.app.upgrade() else { return false };
        if let Some(p) = app.pestana_como::<PestanaUsuarios>(&self.raiz.clone().upcast()) {
            p.refrescar();
        }
        true
    }
    fn puede_cerrar(&self) -> bool {
        !self.pendiente()
    }
    fn como_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbcontroler_motor::Valor;

    fn base() -> AmbitoPermiso {
        AmbitoPermiso::Base("tienda".into())
    }

    #[test]
    fn comprobacion_tras_aplicar() {
        let b = AmbitoPermiso::Base("tienda".into());
        let sel = Permiso { privilegio: "SELECT".into(), ambito: b.clone(), estado: EstadoPermiso::Concedido, columnas: vec![] };
        let leido = DetalleCuenta { cuenta: Cuenta { nombre: "a".into(), caduca: Some("2030-01-01 00:00:00+01".into()), ..Default::default() }, permisos: vec![] };
        let mut esperado = leido.clone();
        esperado.cuenta.caduca = Some("2030-01-01".into());
        // Solo cambia el formato de la fecha: nada pendiente.
        assert!(sin_aplicar(&esperado, &leido).is_empty());
        esperado.permisos.push(sel);
        let f = sin_aplicar(&esperado, &leido);
        assert_eq!(f.len(), 1);
        assert!(f[0].contains("SELECT"), "{f:?}");
        // «Todas las tablas» se lee tabla a tabla: no es un fallo.
        let todas = Permiso { privilegio: "SELECT".into(), ambito: AmbitoPermiso::TodasLasTablas { esquema: "ventas".into() }, estado: EstadoPermiso::Concedido, columnas: vec![] };
        let tabla = |n: &str, tipo| Permiso {
            privilegio: "SELECT".into(),
            ambito: AmbitoPermiso::Objeto { base: None, esquema: Some("ventas".into()), nombre: n.into(), tipo },
            estado: EstadoPermiso::Concedido,
            columnas: vec![],
        };
        let pedido = DetalleCuenta { cuenta: leido.cuenta.clone(), permisos: vec![todas] };
        let quedado = DetalleCuenta { cuenta: leido.cuenta.clone(), permisos: vec![tabla("t1", TipoObjetoPermiso::Tabla), tabla("t2", TipoObjetoPermiso::Tabla)] };
        assert!(sin_aplicar(&pedido, &quedado).is_empty(), "{:?}", sin_aplicar(&pedido, &quedado));
        // Una secuencia pedida como tabla y leída como secuencia, tampoco.
        let pedido = DetalleCuenta { cuenta: leido.cuenta.clone(), permisos: vec![tabla("s", TipoObjetoPermiso::Tabla)] };
        let quedado = DetalleCuenta { cuenta: leido.cuenta.clone(), permisos: vec![tabla("s", TipoObjetoPermiso::Secuencia)] };
        assert!(sin_aplicar(&pedido, &quedado).is_empty());
        // El mismo objeto con otro tipo es el mismo sitio.
        let t = |tipo| AmbitoPermiso::Objeto { base: Some("b".into()), esquema: None, nombre: "s".into(), tipo };
        assert!(mismo_lugar(&t(TipoObjetoPermiso::Tabla), &t(TipoObjetoPermiso::Secuencia)));
        assert!(!mismo_lugar(&b, &AmbitoPermiso::Base("otra".into())));
        assert!(lleva_host(Dialecto::MySql, TipoCuenta::Rol));
        assert!(!lleva_host(Dialecto::MariaDb, TipoCuenta::Rol) && lleva_host(Dialecto::MariaDb, TipoCuenta::Usuario));
        assert!(!lleva_host(Dialecto::Postgres, TipoCuenta::Usuario));
    }

    #[test]
    fn ciclo_de_la_casilla() {
        use EstadoPermiso::*;
        let mut e = None;
        let mut visto = Vec::new();
        for _ in 0..4 {
            e = siguiente_estado(e, false);
            visto.push(e);
        }
        assert_eq!(visto, [Some(Concedido), Some(ConDelegacion), None, Some(Concedido)]);
        let mut e = None;
        let mut visto = Vec::new();
        for _ in 0..4 {
            e = siguiente_estado(e, true);
            visto.push(e);
        }
        assert_eq!(visto, [Some(Concedido), Some(ConDelegacion), Some(Denegado), None]);
    }

    #[test]
    fn poner_y_quitar_permisos() {
        let mut v = vec![Permiso { privilegio: "SELECT".into(), ambito: base(), estado: EstadoPermiso::Concedido, columnas: vec!["a".into()] }];
        poner_estado(&mut v, &base(), "select", Some(EstadoPermiso::Concedido));
        // El de columnas no cuenta como el del objeto entero.
        assert_eq!(v.len(), 2);
        assert_eq!(estado_de(&v, &base(), "SELECT"), Some(EstadoPermiso::Concedido));
        poner_estado(&mut v, &base(), "SELECT", Some(EstadoPermiso::ConDelegacion));
        assert_eq!(v.len(), 2);
        assert_eq!(estado_de(&v, &base(), "select"), Some(EstadoPermiso::ConDelegacion));
        poner_estado(&mut v, &base(), "SELECT", None);
        assert_eq!(v.len(), 1);
        assert!(!v[0].columnas.is_empty());
        assert_eq!(estado_de(&v, &base(), "SELECT"), None);
    }

    #[test]
    fn atajos() {
        let disp: Vec<String> = ["SELECT", "INSERT", "UPDATE", "DELETE", "CREATE", "DROP", "GRANT OPTION"].iter().map(|s| s.to_string()).collect();
        let mut v = vec![Permiso { privilegio: "SELECT".into(), ambito: base(), estado: EstadoPermiso::ConDelegacion, columnas: vec![] }];
        aplicar_atajo(&mut v, &base(), &disp, Atajo::SoloLectura);
        assert_eq!(v.len(), 1);
        // Lo que ya estaba con delegación se queda así.
        assert_eq!(v[0].estado, EstadoPermiso::ConDelegacion);
        aplicar_atajo(&mut v, &base(), &disp, Atajo::LecturaEscritura);
        let mut p: Vec<&str> = v.iter().map(|p| p.privilegio.as_str()).collect();
        p.sort();
        assert_eq!(p, ["DELETE", "INSERT", "SELECT", "UPDATE"]);
        aplicar_atajo(&mut v, &base(), &disp, Atajo::Todo);
        assert_eq!(v.len(), 6);
        assert!(estado_de(&v, &base(), "GRANT OPTION").is_none());
        aplicar_atajo(&mut v, &base(), &disp, Atajo::Nada);
        assert!(v.is_empty());
        // Si lo único que hay es ALL, «Todo» es ALL; lo denegado pasa a concedido.
        let solo = vec!["ALL".to_string()];
        let mut v = vec![Permiso { privilegio: "ALL".into(), ambito: base(), estado: EstadoPermiso::Denegado, columnas: vec![] }];
        aplicar_atajo(&mut v, &base(), &solo, Atajo::Todo);
        assert_eq!(estado_de(&v, &base(), "ALL"), Some(EstadoPermiso::Concedido));
    }

    #[test]
    fn filas_a_conjunto() {
        let filas: Vec<Fila> = vec![vec![Valor::Texto("ana".into()), Valor::Nulo, Valor::Booleano(true), Valor::Entero(3)].into_boxed_slice()];
        let c = conjunto(vec!["nombre".into(), "host".into(), "bloqueada".into(), "limite".into()], &filas);
        assert_eq!(c.filas, vec![vec![Some("ana".to_string()), None, Some("true".to_string()), Some("3".to_string())]]);
        assert_eq!(c.valor(&c.filas[0], "NOMBRE"), Some("ana"));
        assert!(c.si(&c.filas[0], "bloqueada"));
        assert_eq!(c.valor(&c.filas[0], "host"), None);
    }

    #[test]
    fn roles_con_y_sin_host() {
        let r = Cuenta { nombre: "lectores".into(), host: Some("%".into()), tipo: TipoCuenta::Rol, ..Default::default() };
        let r2 = Cuenta { nombre: "admin".into(), host: Some("localhost".into()), tipo: TipoCuenta::Rol, ..Default::default() };
        assert_eq!(id_rol(&r), "lectores");
        assert_eq!(id_rol(&r2), "admin@localhost");
        let mut l = vec!["lectores@%".to_string()];
        assert!(es_miembro(&l, &r));
        poner_miembro(&mut l, &r2, true);
        poner_miembro(&mut l, &r, false);
        assert_eq!(l, ["admin@localhost"]);
    }

    #[test]
    fn edicion_y_validacion() {
        let d = Dialecto::MySql;
        let mut e = Edicion::de(Cuenta { tipo: TipoCuenta::Usuario, host: Some("%".into()), ..Default::default() }, true);
        assert!(!e.pendiente());
        assert!(e.validar(d).is_err());
        e.despues.cuenta.nombre = "ana".into();
        e.clave = "x".into();
        assert!(e.pendiente());
        assert_eq!(e.validar(d), Err("Las dos contraseñas no coinciden".to_string()));
        e.clave2 = "x".into();
        assert!(e.validar(d).is_ok());
        e.despues.cuenta.host = Some(" ".into());
        assert!(e.validar(d).is_err());
        // Una cuenta que ya existe sin tocar no tiene cambios.
        let e = Edicion::de(Cuenta { nombre: "luis".into(), ..Default::default() }, false);
        assert!(!e.pendiente() && e.cambios().is_empty());
    }

    #[test]
    fn contrasenas_tapadas() {
        let c = Cuenta { nombre: "ana".into(), ..Default::default() };
        let v = enmascarar(&[Cambio::Crear { cuenta: c.clone(), clave: Some("secreta".into()) }, Cambio::CambiarClave { cuenta: c.clone(), clave: "otra".into() }, Cambio::Borrar(c.clone())]);
        assert!(!format!("{v:?}").contains("secreta") && !format!("{v:?}").contains("otra"));
        assert!(matches!(&v[2], Cambio::Borrar(_)));
        assert!(matches!(&enmascarar(&[Cambio::Crear { cuenta: c, clave: None }])[0], Cambio::Crear { clave: None, .. }));
    }

    #[test]
    fn ambitos_sin_repetir() {
        let p = |a: AmbitoPermiso| Permiso { privilegio: "SELECT".into(), ambito: a, estado: EstadoPermiso::Concedido, columnas: vec![] };
        let v = ambitos_de(&[p(AmbitoPermiso::Servidor), p(base()), p(AmbitoPermiso::Servidor)]);
        assert_eq!(v, [AmbitoPermiso::Servidor, base()]);
    }

    #[test]
    fn opciones_por_clase() {
        let cat = Catalogo::vacio(Dialecto::SqlServer);
        assert_eq!(opciones_de(Clase::Base, Motor::SqlServer, Some("ventas"), &["otra".into()], &cat), [AmbitoPermiso::Base("ventas".into())]);
        assert_eq!(opciones_de(Clase::Base, Motor::Postgres, Some("ventas"), &["a".into(), "b".into()], &cat).len(), 2);
        assert_eq!(opciones_de(Clase::Base, Motor::MariaDb, None, &["mi_base".into()], &cat), [AmbitoPermiso::Base("mi\\_base".into())]);
        assert_eq!(opciones_de(Clase::Base, Motor::Postgres, None, &["mi_base".into()], &cat), [AmbitoPermiso::Base("mi_base".into())]);
        assert!(opciones_de(Clase::Objeto, Motor::Postgres, None, &[], &cat).is_empty());
    }
}
