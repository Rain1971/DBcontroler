//! Asistente de conexión nueva o de edición, en cuatro pasos: motor,
//! servidor o archivo, seguridad (TLS, SSH, solo lectura) y aspecto
//! (nombre, entorno, color, carpeta). «Probar conexión» funciona en
//! cualquier paso y enseña la versión y la latencia.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use dbcontroler_motor::Motor;
use dbcontroler_motor::perfil::{Autenticacion, AutenticacionSsh, Confirmar, Entorno, ModoTls, OpcionesSsh, PerfilConexion};
use dbcontroler_motor::secretos::{Secreto, SecretosPerfil};
use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;

use crate::app::App;
use crate::widgets;

const PASOS: [&str; 4] = ["Motor", "Conexión", "Seguridad", "Aspecto"];
const ENTORNOS: [Entorno; 4] = [Entorno::Desarrollo, Entorno::Pruebas, Entorno::Produccion, Entorno::Ninguno];
const TLS: [(ModoTls, &str); 5] = [
    (ModoTls::Desactivado, "Sin cifrar"),
    (ModoTls::Preferido, "Cifrar si el servidor puede"),
    (ModoTls::Requerido, "Cifrar siempre"),
    (ModoTls::VerificarCa, "Cifrar y verificar la autoridad"),
    (ModoTls::VerificarTodo, "Cifrar y verificar autoridad y nombre"),
];

/// ¿Es la propia máquina? (vacío, localhost, 127.x, ::1 o un socket).
pub fn host_local(host: &str) -> bool {
    host.is_empty() || host == "localhost" || host.starts_with("127.") || host == "::1" || host.starts_with('/')
}

/// Aviso del cifrado para un servidor que no es local.
fn aviso_tls_texto(host: &str, modo: ModoTls) -> &'static str {
    if host_local(host) {
        return "";
    }
    match modo {
        ModoTls::Desactivado => "La conexión irá sin cifrar: la contraseña y los datos viajan en claro por la red.",
        ModoTls::Preferido => {
            "Si el servidor no ofrece TLS, o solo ofrece un TLS antiguo que se rechaza, se conectará sin cifrar (y se avisará); el certificado no \
             se comprueba: para un servidor en otra máquina, elija «verificar»."
        }
        ModoTls::Requerido => "Va cifrada, pero el certificado del servidor no se comprueba: alguien en medio podría suplantarlo.",
        _ => "",
    }
}

/// Resultado de «Probar conexión» cuando conecta. Si va sin cifrar por un
/// TLS antiguo, lo dice.
fn texto_prueba_correcta(info: &dbcontroler_motor::introspeccion::InfoServidor, base: &str, ms: u128) -> String {
    let mut t = format!("✓ Conexión correcta: {}{base} · {ms} ms", info.version_texto);
    if info.cifrado_antiguo {
        t.push_str(&format!(
            "\n⚠ Va {}: el servidor solo admite TLS 1.0 o 1.1 o cifrados obsoletos, que DBcontroler rechaza. Los datos viajarán en claro por la red.",
            dbcontroler_motor::tls::MARCA_CIFRADO_ANTIGUO
        ));
    }
    t
}

struct Formulario {
    original: Option<PerfilConexion>,
    motor: Cell<Motor>,
    paso: Cell<usize>,
    pila: gtk::Stack,
    pasos: gtk::Box,
    // Servidor
    host: gtk::Entry,
    puerto: gtk::SpinButton,
    base: gtk::Entry,
    usuario: gtk::Entry,
    clave: gtk::PasswordEntry,
    guardar_clave: gtk::CheckButton,
    instancia: gtk::Entry,
    fila_instancia: gtk::Box,
    // SQLite
    archivo: gtk::Entry,
    datos: gtk::Stack,
    // Seguridad
    tls: gtk::DropDown,
    usar_ssh: gtk::Switch,
    ssh_host: gtk::Entry,
    ssh_puerto: gtk::SpinButton,
    ssh_usuario: gtk::Entry,
    ssh_auth: gtk::DropDown,
    ssh_clave: gtk::Entry,
    ssh_secreto: gtk::PasswordEntry,
    ssh_guardar: gtk::CheckButton,
    solo_lectura: gtk::Switch,
    autocommit: gtk::Switch,
    confirmar: gtk::DropDown,
    // Aspecto
    nombre: gtk::Entry,
    entorno: Cell<Entorno>,
    botones_entorno: Vec<gtk::ToggleButton>,
    color_propio: gtk::CheckButton,
    color: gtk::ColorDialogButton,
    carpeta: gtk::Entry,
    // Pie
    resultado: gtk::Label,
    errores: gtk::Label,
    anterior: gtk::Button,
    siguiente: gtk::Button,
    botones_motor: RefCell<Vec<(Motor, gtk::ToggleButton)>>,
}

/// Abre el asistente (para editar si se da un perfil).
pub fn abrir(app: &Rc<App>, perfil: Option<PerfilConexion>) {
    let f = construir(app, perfil.clone());
    if perfil.is_some() {
        f.ir(1);
    }
}

/// Abre el asistente con un motor ya elegido, en el segundo paso.
pub fn abrir_con_motor(app: &Rc<App>, motor: Motor) {
    let f = construir(app, None);
    f.elegir_motor(motor);
    f.ir(1);
}

fn construir(app: &Rc<App>, perfil: Option<PerfilConexion>) -> Rc<Formulario> {
    let p = perfil.clone().unwrap_or_else(|| PerfilConexion::nuevo("", Motor::Postgres));
    let cuerpo = widgets::vbox(16);
    cuerpo.set_size_request(640, -1);
    let pasos = widgets::hbox(8);
    pasos.add_css_class("pasos");
    cuerpo.append(&pasos);
    let pila = gtk::Stack::new();
    pila.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
    pila.set_vhomogeneous(false);
    cuerpo.append(&pila);

    // Paso 1: motor.
    let p1 = widgets::vbox(12);
    p1.append(&widgets::etiqueta("¿Con qué base de datos se va a conectar?", &["grande"]));
    let rejilla = gtk::FlowBox::new();
    rejilla.set_selection_mode(gtk::SelectionMode::None);
    rejilla.set_max_children_per_line(5);
    rejilla.set_min_children_per_line(3);
    rejilla.set_column_spacing(10);
    rejilla.set_row_spacing(10);
    p1.append(&rejilla);
    pila.add_named(&p1, Some("0"));

    // Paso 2: servidor o archivo.
    let host = widgets::entrada(&p.host, "localhost o db.ejemplo.org");
    let puerto = gtk::SpinButton::with_range(0.0, 65535.0, 1.0);
    puerto.set_value(f64::from(p.puerto.unwrap_or(0)));
    puerto.set_tooltip_text(Some("0 = el de serie del motor"));
    let base = widgets::entrada(&p.base, "nombre de la base (opcional)");
    let usuario = widgets::entrada(&p.usuario, "usuario");
    let clave = gtk::PasswordEntry::new();
    clave.set_show_peek_icon(true);
    if perfil.is_some() {
        clave.set_placeholder_text(Some("(sin cambios)"));
    }
    let guardar_clave = gtk::CheckButton::with_label("Guardar la contraseña en el llavero del sistema");
    guardar_clave.set_active(p.autenticacion != Autenticacion::Preguntar);
    let instancia = widgets::entrada(p.instancia.as_deref().unwrap_or(""), "SQLEXPRESS (opcional)");
    let servidor = widgets::vbox(12);
    let g = gtk::Grid::new();
    g.set_column_spacing(12);
    g.set_row_spacing(12);
    g.attach(&widgets::campo("Servidor", &host), 0, 0, 2, 1);
    g.attach(&widgets::campo("Puerto", &puerto), 2, 0, 1, 1);
    g.attach(&widgets::campo("Base de datos", &base), 0, 1, 3, 1);
    g.attach(&widgets::campo("Usuario", &usuario), 0, 2, 1, 1);
    g.attach(&widgets::campo("Contraseña", &clave), 1, 2, 2, 1);
    host.set_hexpand(true);
    servidor.append(&g);
    servidor.append(&guardar_clave);
    let fila_instancia = widgets::campo("Instancia de SQL Server", &instancia);
    servidor.append(&fila_instancia);
    servidor.append(&widgets::parrafo(
        "Las contraseñas nunca se guardan en archivos: van al llavero del sistema (GNOME Keyring, KWallet o KeePassXC). Si no la guarda, se le pedirá al conectar.",
        &["tenue", "pequeno"],
    ));
    let archivo = widgets::entrada(&p.archivo.as_ref().map(|a| a.display().to_string()).unwrap_or_default(), "/ruta/a/la/base.sqlite");
    archivo.set_hexpand(true);
    let elegir = widgets::boton("Elegir…", Some("document-open-symbolic"), "cristal");
    let crear = widgets::boton("Crear base nueva…", Some("document-new-symbolic"), "cristal");
    let fila_archivo = widgets::hbox(8);
    fila_archivo.append(&archivo);
    fila_archivo.append(&elegir);
    fila_archivo.append(&crear);
    let sqlite = widgets::vbox(12);
    sqlite.append(&widgets::campo("Archivo de la base de datos", &fila_archivo));
    sqlite.append(&widgets::parrafo("Con «Crear base nueva» se crea un archivo vacío al conectar por primera vez.", &["tenue", "pequeno"]));
    let datos = gtk::Stack::new();
    datos.add_named(&servidor, Some("servidor"));
    datos.add_named(&sqlite, Some("sqlite"));
    datos.set_vhomogeneous(false);
    pila.add_named(&datos, Some("1"));

    // Paso 3: seguridad.
    let p3 = widgets::vbox(12);
    let tls = gtk::DropDown::from_strings(&TLS.iter().map(|x| x.1).collect::<Vec<_>>());
    tls.set_selected(TLS.iter().position(|x| x.0 == p.tls.modo).unwrap_or(1) as u32);
    p3.append(&widgets::fila_ajuste("Cifrado (TLS)", "Para servidores en otra máquina, mejor «verificar».", &tls));
    // Aviso cuando el servidor no es local y el modo no verifica el
    // certificado (o permite ir sin cifrar).
    let aviso_tls = widgets::parrafo("", &["aviso-texto", "pequeno"]);
    p3.append(&aviso_tls);
    {
        let actualizar = {
            let (h, t, a) = (host.clone(), tls.clone(), aviso_tls.clone());
            Rc::new(move || {
                let modo = TLS.get(t.selected() as usize).map(|x| x.0).unwrap_or_default();
                let texto = aviso_tls_texto(h.text().trim(), modo);
                a.set_text(texto);
                a.set_visible(!texto.is_empty());
            })
        };
        actualizar();
        let f = actualizar.clone();
        tls.connect_selected_notify(move |_| f());
        host.connect_changed(move |_| actualizar());
    }
    let usar_ssh = gtk::Switch::new();
    usar_ssh.set_active(p.ssh.is_some());
    p3.append(&widgets::fila_ajuste("Túnel SSH", "Conectar a través de un servidor intermedio (bastión).", &usar_ssh));
    let s = p.ssh.clone().unwrap_or(OpcionesSsh {
        host: String::new(),
        puerto: 22,
        usuario: String::new(),
        autenticacion: AutenticacionSsh::Agente,
        clave_privada: None,
        guardar_secreto: true,
        mantener_vivo_s: 30,
    });
    let ssh_host = widgets::entrada(&s.host, "bastion.ejemplo.org");
    let ssh_puerto = gtk::SpinButton::with_range(1.0, 65535.0, 1.0);
    ssh_puerto.set_value(f64::from(s.puerto));
    let ssh_usuario = widgets::entrada(&s.usuario, "usuario");
    let ssh_auth = widgets::desplegable(&["Agente SSH", "Clave privada", "Contraseña"], match s.autenticacion {
        AutenticacionSsh::Agente => 0,
        AutenticacionSsh::Clave => 1,
        AutenticacionSsh::Contrasena => 2,
    });
    let ssh_clave = widgets::entrada(&s.clave_privada.map(|c| c.display().to_string()).unwrap_or_default(), "~/.ssh/id_ed25519");
    let ssh_secreto = gtk::PasswordEntry::new();
    ssh_secreto.set_show_peek_icon(true);
    let gs = gtk::Grid::new();
    gs.set_column_spacing(12);
    gs.set_row_spacing(10);
    gs.attach(&widgets::campo("Servidor SSH", &ssh_host), 0, 0, 2, 1);
    gs.attach(&widgets::campo("Puerto", &ssh_puerto), 2, 0, 1, 1);
    gs.attach(&widgets::campo("Usuario", &ssh_usuario), 0, 1, 1, 1);
    gs.attach(&widgets::campo("Autenticación", &ssh_auth), 1, 1, 2, 1);
    gs.attach(&widgets::campo("Clave privada", &ssh_clave), 0, 2, 3, 1);
    gs.attach(&widgets::campo("Contraseña o frase", &ssh_secreto), 0, 3, 3, 1);
    let ssh_guardar = gtk::CheckButton::with_label("Guardar la contraseña o la frase en el llavero del sistema");
    ssh_guardar.set_active(s.guardar_secreto);
    gs.attach(&ssh_guardar, 0, 4, 3, 1);
    ssh_host.set_hexpand(true);
    let rev_ssh = gtk::Revealer::new();
    rev_ssh.set_child(Some(&gs));
    rev_ssh.set_reveal_child(usar_ssh.is_active());
    {
        let r = rev_ssh.clone();
        usar_ssh.connect_active_notify(move |s| r.set_reveal_child(s.is_active()));
    }
    p3.append(&rev_ssh);
    let solo_lectura = gtk::Switch::new();
    solo_lectura.set_active(p.solo_lectura);
    p3.append(&widgets::fila_ajuste("Solo lectura", "Impide cualquier cambio, también en el servidor.", &solo_lectura));
    let autocommit = gtk::Switch::new();
    autocommit.set_active(p.autocommit);
    p3.append(&widgets::fila_ajuste("Confirmar automáticamente", "Si se desactiva, los cambios quedan en una transacción hasta que pulse «Confirmar».", &autocommit));
    let confirmar = widgets::desplegable(&["Según el entorno", "Siempre", "Solo lo peligroso"], match p.confirmar {
        Confirmar::Auto => 0,
        Confirmar::Siempre => 1,
        Confirmar::Peligroso => 2,
    });
    p3.append(&widgets::fila_ajuste("Pedir confirmación", "En producción se confirma todo lo que modifique datos.", &confirmar));
    pila.add_named(&p3, Some("2"));

    // Paso 4: aspecto.
    let p4 = widgets::vbox(14);
    let nombre = widgets::entrada(&p.nombre, "Tienda (producción)");
    p4.append(&widgets::campo("Nombre", &nombre));
    let fila_ent = widgets::hbox(8);
    let mut botones_entorno = Vec::new();
    for e in ENTORNOS {
        let b = gtk::ToggleButton::new();
        b.add_css_class("opcion");
        let c = widgets::hbox(8);
        c.append(&widgets::franja(e.color(), 12));
        c.append(&gtk::Label::new(Some(e.nombre())));
        if let Some(fr) = c.first_child() {
            fr.set_size_request(14, 14);
            fr.set_hexpand(false);
        }
        b.set_child(Some(&c));
        if let Some(pr) = botones_entorno.first() {
            b.set_group(Some(pr));
        }
        b.set_active(p.entorno == e);
        fila_ent.append(&b);
        botones_entorno.push(b);
    }
    p4.append(&widgets::campo("Entorno", &fila_ent));
    p4.append(&widgets::parrafo("El color del entorno aparece en la pestaña, el árbol y la barra; en producción, además, un borde rojo y confirmaciones.", &["tenue", "pequeno"]));
    let color = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
    let color_propio = gtk::CheckButton::with_label("Usar un color propio");
    color_propio.set_active(p.color.is_some());
    if let Some(c) = &p.color
        && let Ok(rgba) = gtk::gdk::RGBA::parse(c)
    {
        color.set_rgba(&rgba);
    }
    let fila_color = widgets::hbox(10);
    fila_color.append(&color_propio);
    fila_color.append(&color);
    p4.append(&fila_color);
    let carpeta = widgets::entrada(&p.carpeta, "Clientes/ACME (opcional)");
    p4.append(&widgets::campo("Carpeta", &carpeta));
    pila.add_named(&p4, Some("3"));

    // Pie.
    let resultado = widgets::etiqueta("", &["pequeno"]);
    resultado.set_wrap(true);
    let errores = widgets::etiqueta("", &["error-texto", "pequeno"]);
    errores.set_wrap(true);
    cuerpo.append(&resultado);
    cuerpo.append(&errores);
    let pie = widgets::hbox(8);
    let probar = widgets::boton("Probar conexión", Some("network-transmit-receive-symbolic"), "cristal");
    let anterior = widgets::boton("Anterior", Some("go-previous-symbolic"), "cristal");
    let siguiente = widgets::boton("Siguiente", Some("go-next-symbolic"), "principal");
    pie.append(&probar);
    pie.append(&widgets::relleno());
    pie.append(&anterior);
    pie.append(&siguiente);

    let f = Rc::new(Formulario {
        original: perfil.clone(),
        motor: Cell::new(p.motor),
        paso: Cell::new(0),
        pila,
        pasos,
        host,
        puerto,
        base,
        usuario,
        clave,
        guardar_clave,
        instancia,
        fila_instancia,
        archivo,
        datos,
        tls,
        usar_ssh,
        ssh_host,
        ssh_puerto,
        ssh_usuario,
        ssh_auth,
        ssh_clave,
        ssh_secreto,
        ssh_guardar,
        solo_lectura,
        autocommit,
        confirmar,
        nombre,
        entorno: Cell::new(p.entorno),
        botones_entorno,
        color_propio,
        color,
        carpeta,
        resultado,
        errores,
        anterior: anterior.clone(),
        siguiente: siguiente.clone(),
        botones_motor: RefCell::new(Vec::new()),
    });

    // Motores.
    let mut primero: Option<gtk::ToggleButton> = None;
    for m in Motor::TODOS {
        let b = gtk::ToggleButton::new();
        b.add_css_class("opcion");
        b.add_css_class("motor-grande");
        let c = widgets::vbox(6);
        let i = crate::iconos::motor(m, 48);
        i.set_halign(gtk::Align::Center);
        c.append(&i);
        let t = gtk::Label::new(Some(m.nombre()));
        t.add_css_class("titulo-tarjeta");
        c.append(&t);
        let d = widgets::parrafo(crate::iconos::descripcion_motor(m), &["dim", "pequeno"]);
        d.set_justify(gtk::Justification::Center);
        d.set_max_width_chars(16);
        d.set_xalign(0.5);
        c.append(&d);
        b.set_child(Some(&c));
        if let Some(pr) = &primero {
            b.set_group(Some(pr));
        } else {
            primero = Some(b.clone());
        }
        b.set_active(m == p.motor);
        let f2 = Rc::downgrade(&f);
        b.connect_toggled(move |b| {
            if b.is_active()
                && let Some(f) = f2.upgrade()
            {
                f.elegir_motor(m);
            }
        });
        rejilla.insert(&b, -1);
        f.botones_motor.borrow_mut().push((m, b));
    }
    for (i, b) in f.botones_entorno.iter().enumerate() {
        let f2 = Rc::downgrade(&f);
        b.connect_toggled(move |b| {
            if b.is_active()
                && let Some(f) = f2.upgrade()
            {
                f.entorno.set(ENTORNOS[i]);
            }
        });
    }
    f.elegir_motor(p.motor);

    // Ventana.
    let titulo = if perfil.is_some() { "Editar la conexión" } else { "Conexión nueva" };
    // El pie (probar, anterior, siguiente) fuera de la parte que se
    // desplaza: siempre a la vista.
    let v = widgets::dialogo_con_pie(app.ventana.upcast_ref(), titulo, &cuerpo, &pie, |_, _| true);
    {
        let (f2, v2) = (f.clone(), v.clone());
        anterior.connect_clicked(move |_| {
            let _ = &v2;
            f2.ir(f2.paso.get().saturating_sub(1));
        });
        let (f2, a, v2) = (f.clone(), app.clone(), v.clone());
        siguiente.connect_clicked(move |_| {
            if f2.paso.get() < PASOS.len() - 1 {
                f2.ir(f2.paso.get() + 1);
            } else {
                f2.guardar(&a, &v2);
            }
        });
        let (f2, a) = (f.clone(), app.clone());
        probar.connect_clicked(move |b| f2.probar(&a, b));
        let (f2, v2) = (f.clone(), v.clone());
        elegir.connect_clicked(move |_| {
            let d = gtk::FileDialog::new();
            d.set_title("Elegir la base SQLite");
            let f3 = f2.clone();
            d.open(Some(&v2), gtk::gio::Cancellable::NONE, move |r| {
                if let Ok(x) = r
                    && let Some(p) = x.path()
                {
                    f3.poner_archivo(p);
                }
            });
        });
        let (f2, v2) = (f.clone(), v.clone());
        crear.connect_clicked(move |_| {
            let d = gtk::FileDialog::new();
            d.set_title("Crear una base SQLite nueva");
            d.set_initial_name(Some("nueva.sqlite"));
            let f3 = f2.clone();
            d.save(Some(&v2), gtk::gio::Cancellable::NONE, move |r| {
                if let Ok(x) = r
                    && let Some(p) = x.path()
                {
                    f3.poner_archivo(p);
                }
            });
        });
    }
    f.ir(0);
    f
}

impl Formulario {
    fn elegir_motor(&self, m: Motor) {
        self.motor.set(m);
        for (x, b) in self.botones_motor.borrow().iter() {
            if *x == m && !b.is_active() {
                b.set_active(true);
            }
        }
        self.datos.set_visible_child_name(if m == Motor::Sqlite { "sqlite" } else { "servidor" });
        self.fila_instancia.set_visible(m == Motor::SqlServer);
        self.puerto.set_tooltip_text(Some(&format!("0 = el de serie ({})", m.puerto_por_defecto().unwrap_or(0))));
        // Si el puerto es el de serie de otro motor (o ninguno), se pone el de este.
        let actual = self.puerto.value() as u16;
        if actual == 0 || Motor::TODOS.iter().any(|x| x.puerto_por_defecto() == Some(actual)) {
            self.puerto.set_value(f64::from(m.puerto_por_defecto().unwrap_or(0)));
        }
        if self.nombre.text().is_empty() && self.original.is_none() {
            self.nombre.set_placeholder_text(Some(&format!("Mi {}", m.nombre())));
        }
    }

    fn poner_archivo(&self, p: PathBuf) {
        self.archivo.set_text(&p.display().to_string());
        if self.nombre.text().trim().is_empty()
            && let Some(n) = p.file_stem()
        {
            self.nombre.set_text(&n.to_string_lossy());
        }
    }

    fn ir(&self, paso: usize) {
        self.paso.set(paso);
        self.pila.set_visible_child_name(&paso.to_string());
        widgets::vaciar(&self.pasos);
        for (i, t) in PASOS.iter().enumerate() {
            if i > 0 {
                let l = widgets::hbox(0);
                l.add_css_class("linea-paso");
                if i <= paso {
                    l.add_css_class("hecho");
                }
                l.set_valign(gtk::Align::Center);
                l.set_hexpand(true);
                self.pasos.append(&l);
            }
            let caja = widgets::hbox(6);
            caja.add_css_class("paso");
            caja.add_css_class(if i < paso { "hecho" } else if i == paso { "actual" } else { "pendiente" });
            let n = gtk::Label::new(Some(&if i < paso { "✓".to_string() } else { (i + 1).to_string() }));
            n.add_css_class("numero-paso");
            caja.append(&n);
            caja.append(&gtk::Label::new(Some(t)));
            self.pasos.append(&caja);
        }
        self.anterior.set_sensitive(paso > 0);
        if let Some(l) = self.siguiente.child().and_then(|c| c.last_child()).and_downcast::<gtk::Label>() {
            l.set_text(if paso == PASOS.len() - 1 { "Guardar" } else { "Siguiente" });
        }
        self.errores.set_text("");
    }

    /// Perfil y secretos a partir del formulario.
    fn leer(&self) -> (PerfilConexion, SecretosPerfil) {
        let m = self.motor.get();
        let mut p = self.original.clone().unwrap_or_else(|| PerfilConexion::nuevo("", m));
        p.motor = m;
        let nombre = self.nombre.text().trim().to_string();
        p.nombre = if nombre.is_empty() {
            match m {
                Motor::Sqlite => self.archivo.text().rsplit('/').next().unwrap_or("SQLite").to_string(),
                _ => format!("{} en {}", m.nombre(), self.host.text().trim()),
            }
        } else {
            nombre
        };
        let mut secretos = SecretosPerfil::default();
        if m == Motor::Sqlite {
            let a = self.archivo.text().trim().to_string();
            p.archivo = if a.is_empty() { None } else { Some(PathBuf::from(a)) };
            // Un archivo que todavía no existe se crea al conectar.
            if p.archivo.as_ref().is_some_and(|a| !a.exists()) {
                p.opciones.insert("crear".into(), "sí".into());
            }
            p.host.clear();
            p.autenticacion = Autenticacion::Ninguna;
        } else {
            p.archivo = None;
            p.host = self.host.text().trim().to_string();
            let puerto = self.puerto.value() as u16;
            p.puerto = if puerto == 0 { None } else { Some(puerto) };
            p.base = self.base.text().trim().to_string();
            p.usuario = self.usuario.text().trim().to_string();
            p.autenticacion = if self.guardar_clave.is_active() { Autenticacion::Llavero } else { Autenticacion::Preguntar };
            let clave = self.clave.text().to_string();
            if !clave.is_empty() {
                secretos.base = Some(Secreto::new(clave));
            }
            let inst = self.instancia.text().trim().to_string();
            p.instancia = if m == Motor::SqlServer && !inst.is_empty() { Some(inst) } else { None };
        }
        p.tls.modo = TLS.get(self.tls.selected() as usize).map(|x| x.0).unwrap_or_default();
        p.ssh = if self.usar_ssh.is_active() && m != Motor::Sqlite {
            let clave = self.ssh_clave.text().trim().to_string();
            Some(OpcionesSsh {
                host: self.ssh_host.text().trim().to_string(),
                puerto: self.ssh_puerto.value() as u16,
                usuario: self.ssh_usuario.text().trim().to_string(),
                autenticacion: match self.ssh_auth.selected() {
                    1 => AutenticacionSsh::Clave,
                    2 => AutenticacionSsh::Contrasena,
                    _ => AutenticacionSsh::Agente,
                },
                clave_privada: if clave.is_empty() { None } else { Some(PathBuf::from(clave)) },
                guardar_secreto: self.ssh_guardar.is_active(),
                mantener_vivo_s: 30,
            })
        } else {
            None
        };
        let s = self.ssh_secreto.text().to_string();
        if !s.is_empty() {
            if self.ssh_auth.selected() == 1 {
                secretos.frase_ssh = Some(Secreto::new(s));
            } else {
                secretos.ssh = Some(Secreto::new(s));
            }
        }
        p.solo_lectura = self.solo_lectura.is_active();
        p.autocommit = self.autocommit.is_active();
        p.confirmar = match self.confirmar.selected() {
            1 => Confirmar::Siempre,
            2 => Confirmar::Peligroso,
            _ => Confirmar::Auto,
        };
        p.entorno = self.entorno.get();
        p.color = if self.color_propio.is_active() {
            let c = self.color.rgba();
            Some(format!("#{:02x}{:02x}{:02x}", (c.red() * 255.0) as u8, (c.green() * 255.0) as u8, (c.blue() * 255.0) as u8))
        } else {
            None
        };
        p.carpeta = self.carpeta.text().trim().to_string();
        (p, secretos)
    }

    fn probar(&self, app: &Rc<App>, boton: &gtk::Button) {
        let (p, s) = self.leer();
        if let Err(e) = p.validar() {
            self.errores.set_text(&e.join(" "));
            return;
        }
        self.errores.set_text("");
        self.resultado.set_css_classes(&["pequeno", "dim"]);
        self.resultado.set_text("Probando…");
        boton.set_sensitive(false);
        let inicio = Instant::now();
        let pend = app.servicio.probar(p.clone(), s);
        let (r, b) = (self.resultado.clone(), boton.clone());
        glib::spawn_future_local(async move {
            b.set_sensitive(true);
            match pend.await {
                Ok(info) => {
                    let ms = inicio.elapsed().as_millis();
                    let base = info.base_actual.clone().map(|b| format!(" · base «{b}»")).unwrap_or_default();
                    r.set_text(&texto_prueba_correcta(&info, &base, ms));
                    if info.cifrado_antiguo {
                        r.set_css_classes(&["pequeno", "aviso-texto"]);
                        r.set_tooltip_text(Some(crate::app::AYUDA_CIFRADO_ANTIGUO));
                    } else {
                        r.set_css_classes(&["pequeno", "ok-texto"]);
                        r.set_tooltip_text(None);
                    }
                }
                Err(e) => {
                    r.set_css_classes(&["pequeno", "error-texto"]);
                    let t = match e.traducir(p.motor.dialecto(), None) {
                        Some(t) => format!("{} {}", t.titulo, t.sugerencia.unwrap_or_default()),
                        None => crate::app::explicar_error(&e),
                    };
                    r.set_text(&format!("✕ {t}"));
                }
            }
        });
    }

    fn guardar(&self, app: &Rc<App>, v: &gtk::Window) {
        let (p, s) = self.leer();
        if let Err(e) = p.validar() {
            self.errores.set_text(&e.join(" "));
            return;
        }
        let editar = self.original.is_some();
        let id = p.id;
        let pend = app.servicio.guardar_perfil(p, s);
        let (a, v, err) = (app.clone(), v.clone(), self.errores.clone());
        glib::spawn_future_local(async move {
            match pend.await {
                Ok(l) => {
                    a.poner_perfiles(l);
                    v.close();
                    if editar {
                        a.avisos.mostrar("Conexión guardada. Los cambios se aplican al volver a conectar.", crate::widgets::TipoAviso::Ok);
                    } else {
                        let a2 = a.clone();
                        a.con_conexion(id, move |c| {
                            crate::pantallas::editor::abrir(&a2, Some(c), "");
                        });
                    }
                }
                Err(e) => err.set_text(&format!("No se pudo guardar: {e}")),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aviso_de_cifrado() {
        assert_eq!(aviso_tls_texto("localhost", ModoTls::Desactivado), "");
        assert!(aviso_tls_texto("db.ejemplo.org", ModoTls::Preferido).contains("verificar"));
        assert!(aviso_tls_texto("db.ejemplo.org", ModoTls::Desactivado).contains("sin cifrar"));
        assert_eq!(aviso_tls_texto("db.ejemplo.org", ModoTls::VerificarTodo), "");
        assert!(aviso_tls_texto("db.ejemplo.org", ModoTls::Preferido).contains("TLS antiguo"));
    }

    #[test]
    fn prueba_sin_cifrar_por_tls_antiguo() {
        let mut info = dbcontroler_motor::introspeccion::InfoServidor {
            motor: Motor::MariaDb,
            version_texto: "MariaDB 5.5".into(),
            version: (5, 5),
            usuario: "prueba".into(),
            base_actual: None,
            esquema_actual: None,
            id_sesion: None,
            zona_horaria: None,
            solo_lectura: false,
            cifrada: Some(false),
            cifrado_antiguo: false,
        };
        assert!(!texto_prueba_correcta(&info, "", 3).contains("sin cifrar"));
        info.cifrado_antiguo = true;
        let t = texto_prueba_correcta(&info, "", 3);
        assert!(t.starts_with("✓ Conexión correcta"));
        assert!(t.contains("sin cifrar (el servidor solo ofrece un cifrado antiguo)"));
    }
}
