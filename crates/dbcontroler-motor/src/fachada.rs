//! Fachada para la interfaz.
//!
//! La interfaz es síncrona y vive en el hilo de GTK; el motor es async y
//! vive en un runtime de tokio propio (varios hilos). La fachada los une:
//!
//! * Cada método de [`Servicio`] vuelve enseguida (nunca bloquea) y
//!   devuelve un [`Pendiente<T>`], un `Future` independiente del runtime
//!   que la interfaz espera con `glib::spawn_future_local`. Al soltarlo sin
//!   esperarlo, la operación sigue, pero su resultado se descarta.
//! * Lo que llega poco a poco (filas, progreso) va por canales
//!   `async_channel` acotados: [`Ejecucion::eventos`], [`Trabajo::progreso`].
//! * Lo que el motor necesita preguntar al usuario (huella SSH, contraseña
//!   que no está en el llavero) y los avisos globales (conexión perdida)
//!   llegan por el canal de [`EventoServicio`] que devuelve
//!   [`Servicio::iniciar`].
//!
//! Cada sesión abierta es una tarea de tokio con una cola de órdenes: las
//! órdenes de una sesión se atienden de una en una, en orden. Para que el
//! árbol y el autocompletado no esperen a una consulta larga, cada
//! conexión abierta tiene dos sesiones: la de trabajo (editor, datos,
//! transacciones) y la de metadatos (introspección, catálogo, recuentos),
//! que se abre al primer uso.
//!
//! Seguridad que aplica la fachada (además de la interfaz):
//!
//! * Perfil de solo lectura: rechaza sentencias que no sean de lectura
//!   ([`crate::Error::SoloLectura`]) y abre las transacciones en modo
//!   `READ ONLY` donde existe.
//! * Producción o sentencias peligrosas: sin `Peticion::confirmada`,
//!   devuelve [`crate::Error::RequiereConfirmacion`] con el motivo.
//! * Las contraseñas solo pasan del llavero al controlador; nunca se
//!   guardan en el historial ni en los registros.


use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use dbcontroler_sql::Catalogo;
use dbcontroler_sql::validacion::ClaseSentencia;
use futures::FutureExt;
use futures::channel::oneshot;
use std::panic::AssertUnwindSafe;
use futures::future::BoxFuture;
use uuid::Uuid;

use crate::controlador::{DestinoConexion, Sesion};
use crate::edicion::{LoteCambios, ResultadoCambios};
use crate::ejecucion::{Aislamiento, Cancelacion, Control, Cupo, EventoEjecucion, OrigenPeticion, Peticion, ResumenEjecucion};
use crate::historial::{EntradaHistorial, FiltroHistorial, Historial};
use crate::introspeccion::{
    Ambito, BaseDatos, DetalleRutina, DetalleSecuencia, DetalleTabla, Esquema, InfoServidor, ObjetoResumen, RefObjeto,
    TipoObjeto,
};
use crate::perfil::{Autenticacion, AutenticacionSsh, PerfilConexion, Perfiles};
use crate::plan::Plan;
use crate::rutas::Rutas;
use crate::secretos::{ClaveSecreto, Llavero, Secreto, SecretosPerfil, TipoSecreto};
use crate::ssh::{InteraccionSsh, ParametrosTunel, Tunel};
use crate::transferencia::{InformeImportacion, OpcionesExportacion, PlanImportacion};
use crate::volcado::{InformeVolcado, OpcionesRestauracion, OpcionesVolcado};
use crate::{Error, Result};

/// Resultado futuro de una operación del motor.
#[must_use = "un Pendiente no hace nada visible si no se espera"]
pub struct Pendiente<T> {
    rx: oneshot::Receiver<Result<T>>,
}

impl<T> Pendiente<T> {
    /// Pareja (pendiente, emisor). El motor envía el resultado por el
    /// emisor desde su tarea.
    pub fn nuevo() -> (Pendiente<T>, oneshot::Sender<Result<T>>) {
        let (tx, rx) = oneshot::channel();
        (Pendiente { rx }, tx)
    }

    /// Pendiente ya resuelto.
    pub fn listo(valor: Result<T>) -> Pendiente<T> {
        let (p, tx) = Self::nuevo();
        let _ = tx.send(valor);
        p
    }

    /// Espera bloqueando el hilo. Solo para pruebas y herramientas de
    /// línea de órdenes: nunca en el hilo de GTK.
    pub fn esperar_bloqueando(self) -> Result<T> {
        futures::executor::block_on(self)
    }
}

impl<T> Future for Pendiente<T> {
    type Output = Result<T>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.rx).poll(cx).map(|r| r.unwrap_or_else(|_| Err(Error::Interno("el motor se detuvo".into()))))
    }
}

/// Identificador de una conexión abierta (par de sesiones de un perfil).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IdConexion(pub u64);

/// Conexión abierta.
#[derive(Debug, Clone)]
pub struct ConexionAbierta {
    pub id: IdConexion,
    pub perfil: PerfilConexion,
    pub info: InfoServidor,
}

/// Ejecución en curso.
pub struct Ejecucion {
    /// Eventos en orden (canal acotado: si no se leen, el motor espera).
    pub eventos: async_channel::Receiver<EventoEjecucion>,
    pub cancelacion: Cancelacion,
    /// Para pedir más filas o cerrar el cursor.
    pub cupo: Cupo,
    /// Resumen final (también tras cancelar).
    pub fin: Pendiente<ResumenEjecucion>,
}

/// Progreso de un trabajo largo.
#[derive(Debug, Clone, PartialEq)]
pub struct Progreso {
    /// Fase en español: «Leyendo el archivo», «Insertando filas»…
    pub fase: String,
    pub hecho: u64,
    pub total: Option<u64>,
    /// Elemento actual (tabla que se vuelca…).
    pub detalle: Option<String>,
}

/// Trabajo largo (exportar, importar, volcar, restaurar).
pub struct Trabajo<T> {
    pub progreso: async_channel::Receiver<Progreso>,
    pub cancelacion: Cancelacion,
    pub fin: Pendiente<T>,
}

/// Origen de una exportación.
#[derive(Debug, Clone)]
pub enum OrigenExportacion {
    /// Una consulta (se ejecuta entera, sin cupo).
    Consulta(String),
    /// Una tabla entera.
    Tabla(RefObjeto),
}

/// Pregunta del motor al usuario. Si se suelta el emisor sin responder,
/// cuenta como «no» / cancelar.
#[derive(Debug)]
pub enum Pregunta {
    /// Host SSH desconocido: ¿se acepta la huella?
    HostSsh { host: String, puerto: u16, algoritmo: String, huella: String, respuesta: oneshot::Sender<bool> },
    /// Contraseña o frase que no está guardada. `guardar` = el usuario
    /// marcó «Guardar en el llavero».
    Secreto { conexion: Uuid, mensaje: String, respuesta: oneshot::Sender<Option<(Secreto, bool)>> },
}

/// Eventos globales del servicio.
#[derive(Debug)]
pub enum EventoServicio {
    Pregunta(Pregunta),
    /// Se perdió una conexión (la interfaz ofrece reconectar).
    ConexionPerdida { conexion: IdConexion, error: String },
    /// Nueva entrada del historial (para refrescar su panel).
    Historial(EntradaHistorial),
    /// Aviso no bloqueante (llavero no disponible…).
    Aviso(String),
}

/// Configuración del servicio.
#[derive(Clone)]
pub struct ConfigServicio {
    pub rutas: Rutas,
    pub llavero: Arc<dyn Llavero>,
    /// Hilos del runtime (0 = los de la máquina, hasta 8).
    pub hilos: usize,
    /// Capacidad del canal de eventos de cada ejecución (en lotes).
    pub capacidad_eventos: usize,
    /// Entradas máximas del historial.
    pub maximo_historial: usize,
}


// ───────────────────────────── Tareas de sesión ─────────────────────────────

/// Texto de la carga de un pánico.
fn texto_panico(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "pánico sin mensaje".into())
}

/// Orden para la tarea de una sesión: recibe la sesión prestada.
type Orden = Box<dyn for<'a> FnOnce(&'a mut dyn Sesion) -> BoxFuture<'a, ()> + Send>;

fn orden<F>(f: F) -> Orden
where
    F: for<'a> FnOnce(&'a mut dyn Sesion) -> BoxFuture<'a, ()> + Send + 'static,
{
    Box::new(f)
}

enum Mensaje {
    Orden(Orden),
    /// Sustituye la sesión (reconectar); la vieja se cierra.
    Reemplazar(Box<dyn Sesion>),
    /// Cierra la sesión y termina la tarea.
    Cerrar(oneshot::Sender<()>),
}

/// Cola de órdenes de una sesión que vive en su propia tarea.
#[derive(Clone)]
struct TareaSesion {
    cola: tokio::sync::mpsc::UnboundedSender<Mensaje>,
}

/// Segundos de inactividad tras los que se comprueba que la sesión vive.
const COMPROBAR_VIVA_S: u64 = 60;

impl TareaSesion {
    fn lanzar(rt: &tokio::runtime::Handle, sesion: Box<dyn Sesion>, id: IdConexion, eventos: async_channel::Sender<EventoServicio>) -> Self {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Mensaje>();
        rt.spawn(async move {
            let mut sesion = sesion;
            let mut perdida = false;
            loop {
                let m = tokio::select! {
                    m = rx.recv() => m,
                    _ = tokio::time::sleep(Duration::from_secs(COMPROBAR_VIVA_S)) => {
                        if !perdida && !sesion.viva().await {
                            perdida = true;
                            let _ = eventos.try_send(EventoServicio::ConexionPerdida {
                                conexion: id,
                                error: "el servidor no responde".into(),
                            });
                        }
                        continue;
                    }
                };
                match m {
                    Some(Mensaje::Orden(f)) => {
                        let _ = AssertUnwindSafe(f(&mut *sesion)).catch_unwind().await;
                    }
                    Some(Mensaje::Reemplazar(nueva)) => {
                        let vieja = std::mem::replace(&mut sesion, nueva);
                        let _ = vieja.cerrar().await;
                        perdida = false;
                    }
                    Some(Mensaje::Cerrar(listo)) => {
                        let _ = sesion.cerrar().await;
                        let _ = listo.send(());
                        break;
                    }
                    None => {
                        let _ = sesion.cerrar().await;
                        break;
                    }
                }
            }
        });
        TareaSesion { cola: tx }
    }

    /// Ejecuta `f` con la sesión cuando le toque y devuelve su resultado.
    async fn hacer<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a mut dyn Sesion) -> BoxFuture<'a, Result<T>> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        let o = orden(move |s| {
            Box::pin(async move {
                // Un pánico de una biblioteca (un tipo de dato que no sabe
                // tratar, por ejemplo) se convierte en un error y la sesión
                // sigue viva.
                let r = match AssertUnwindSafe(f(s)).catch_unwind().await {
                    Ok(r) => r,
                    Err(p) => Err(Error::Interno(format!("fallo interno al atender la orden: {}", texto_panico(&p)))),
                };
                let _ = tx.send(r);
            })
        });
        self.cola.send(Mensaje::Orden(o)).map_err(|_| Error::SesionCerrada)?;
        rx.await.map_err(|_| Error::SesionCerrada)?
    }

    async fn cerrar(&self) {
        let (tx, rx) = oneshot::channel();
        if self.cola.send(Mensaje::Cerrar(tx)).is_ok() {
            let _ = rx.await;
        }
    }
}

// ───────────────────────────── Conexiones ─────────────────────────────

/// Conexión abierta: sesión de trabajo, sesión de metadatos (perezosa),
/// el destino ya resuelto (para abrir más sesiones) y el túnel.
struct Conexion {
    perfil: PerfilConexion,
    destino: Mutex<DestinoConexion>,
    info: Mutex<InfoServidor>,
    trabajo: TareaSesion,
    metadatos: tokio::sync::Mutex<Option<TareaSesion>>,
    tunel: Mutex<Option<Tunel>>,
    ambito: Mutex<Option<Ambito>>,
    /// SQLite: bases adjuntas con ATTACH en la sesión de trabajo (nombre y
    /// archivo).
    adjuntas: Mutex<Vec<(String, String)>>,
}

impl Conexion {
    fn destino(&self) -> DestinoConexion {
        self.destino.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn ambito(&self) -> Option<Ambito> {
        self.ambito.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Una base SQLite en memoria no admite una segunda conexión: todo va
    /// por la sesión de trabajo.
    fn sesion_unica(&self) -> bool {
        self.perfil.motor == crate::Motor::Sqlite && self.perfil.archivo.as_deref().is_some_and(|a| a.as_os_str() == ":memory:")
    }
}

/// Estado compartido del servicio (las tareas lo usan a través de `Arc`).
struct Nucleo {
    config: ConfigServicio,
    eventos: async_channel::Sender<EventoServicio>,
    runtime: tokio::runtime::Handle,
    conexiones: Mutex<HashMap<IdConexion, Arc<Conexion>>>,
    siguiente: AtomicU64,
    /// Serializa las escrituras de `conexiones.toml`.
    perfiles: tokio::sync::Mutex<()>,
    historial: Mutex<Option<Historial>>,
    llavero_avisado: AtomicBool,
}

/// Lo que hace falta para conectar: destino y túnel.
struct Resuelto {
    destino: DestinoConexion,
    tunel: Option<Tunel>,
}

impl Nucleo {
    fn conexion(&self, id: IdConexion) -> Result<Arc<Conexion>> {
        self.conexiones.lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned().ok_or(Error::SesionCerrada)
    }

    fn cargar_perfiles(&self) -> Result<Perfiles> {
        Perfiles::cargar(&self.config.rutas.conexiones())
    }

    fn perfil(&self, id: Uuid) -> Result<PerfilConexion> {
        self.cargar_perfiles()?
            .buscar(id)
            .cloned()
            .ok_or_else(|| Error::Configuracion("la conexión ya no existe".into()))
    }

    fn avisar(&self, texto: String) {
        let _ = self.eventos.try_send(EventoServicio::Aviso(texto));
    }

    fn aviso_llavero(&self, e: &Error) {
        if !self.llavero_avisado.swap(true, Ordering::SeqCst) {
            self.avisar(format!("No se puede usar el llavero del sistema ({e}). Las contraseñas se preguntarán al conectar."));
        }
    }

    /// Pregunta un secreto a la interfaz. `Err(Cancelado)` si no contesta.
    async fn preguntar(&self, conexion: Uuid, mensaje: String) -> Result<(Secreto, bool)> {
        let (tx, rx) = oneshot::channel();
        self.eventos
            .send(EventoServicio::Pregunta(Pregunta::Secreto { conexion, mensaje, respuesta: tx }))
            .await
            .map_err(|_| Error::Cancelado)?;
        rx.await.ok().flatten().ok_or(Error::Cancelado)
    }

    /// Secreto de un tipo: el dado, el del llavero o preguntado.
    async fn secreto(
        &self,
        perfil: &PerfilConexion,
        tipo: TipoSecreto,
        dado: Option<Secreto>,
        preguntar: bool,
        mensaje: &str,
    ) -> Result<Option<Secreto>> {
        if let Some(s) = dado.filter(|s| !s.is_empty()) {
            return Ok(Some(s));
        }
        let clave = ClaveSecreto { conexion: perfil.id, tipo };
        match self.config.llavero.leer(&clave).await {
            Ok(Some(s)) => return Ok(Some(s)),
            Ok(None) => {}
            Err(e) => self.aviso_llavero(&e),
        }
        if !preguntar {
            return Ok(None);
        }
        let (s, guardar) = self.preguntar(perfil.id, mensaje.to_string()).await?;
        if guardar
            && let Err(e) = self.config.llavero.guardar(&clave, &crate::secretos::etiqueta(&perfil.nombre, tipo), &s).await
        {
            self.aviso_llavero(&e);
        }
        Ok(Some(s))
    }

    /// Resuelve contraseña y túnel de un perfil.
    async fn resolver(self: &Arc<Self>, perfil: &PerfilConexion, secretos: SecretosPerfil) -> Result<Resuelto> {
        let contrasena = match perfil.autenticacion {
            Autenticacion::Ninguna => None,
            Autenticacion::Llavero => {
                self.secreto(perfil, TipoSecreto::Base, secretos.base.clone(), true, &format!("Contraseña de «{}»", perfil.nombre)).await?
            }
            Autenticacion::Preguntar => match secretos.base.clone().filter(|s| !s.is_empty()) {
                Some(s) => Some(s),
                None => Some(self.preguntar(perfil.id, format!("Contraseña de «{}»", perfil.nombre)).await?.0),
            },
        };
        let mut destino = DestinoConexion::directo(perfil.clone(), contrasena);
        let mut tunel = None;
        if let Some(ssh) = &perfil.ssh {
            let tipo = match ssh.autenticacion {
                AutenticacionSsh::Agente => None,
                AutenticacionSsh::Clave => Some(TipoSecreto::FraseSsh),
                AutenticacionSsh::Contrasena => Some(TipoSecreto::Ssh),
            };
            let secreto = match tipo {
                Some(t) => {
                    let dado = if t == TipoSecreto::Ssh { secretos.ssh.clone() } else { secretos.frase_ssh.clone() };
                    self.secreto(perfil, t, dado, false, "").await?
                }
                None => None,
            };
            let interaccion = Arc::new(InteraccionFachada {
                nucleo: Arc::downgrade(self),
                perfil: perfil.clone(),
                tipo: tipo.unwrap_or(TipoSecreto::FraseSsh),
            });
            let destino_host = if perfil.host.is_empty() { "127.0.0.1".to_string() } else { perfil.host.clone() };
            let t = Tunel::abrir(ParametrosTunel {
                ssh: ssh.clone(),
                secreto,
                destino_host,
                destino_puerto: perfil.puerto_efectivo().unwrap_or(0),
                hosts_conocidos: self.config.rutas.hosts_conocidos(),
                interaccion,
            })
            .await?;
            destino.host = "127.0.0.1".into();
            destino.puerto = Some(t.puerto_local());
            tunel = Some(t);
        }
        Ok(Resuelto { destino, tunel })
    }

    /// Abre una sesión nueva con el destino de una conexión abierta y le
    /// aplica el ámbito elegido.
    async fn sesion_nueva(&self, c: &Conexion) -> Result<Box<dyn Sesion>> {
        let ctrl = crate::motores::controlador(c.perfil.motor);
        let mut s = ctrl.conectar(&c.destino()).await?;
        // Las bases que se adjuntaron en SQLite con ATTACH son de la
        // conexión: se repiten en cada sesión nueva.
        let adjuntas = c.adjuntas.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !adjuntas.is_empty() {
            s.adjuntar(&adjuntas).await?;
        }
        if let Some(a) = c.ambito() {
            s.usar(&a).await?;
        }
        Ok(s)
    }

    /// Tarea de metadatos (se abre al primer uso).
    async fn metadatos(&self, c: &Conexion) -> Result<TareaSesion> {
        if c.sesion_unica() {
            return Ok(c.trabajo.clone());
        }
        let mut m = c.metadatos.lock().await;
        if let Some(t) = m.as_ref() {
            return Ok(t.clone());
        }
        let s = self.sesion_nueva(c).await?;
        let id = self
            .conexiones
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(_, x)| std::ptr::eq(x.as_ref(), c))
            .map(|(id, _)| *id)
            .unwrap_or(IdConexion(0));
        let t = TareaSesion::lanzar(&self.runtime, s, id, self.eventos.clone());
        *m = Some(t.clone());
        Ok(t)
    }

    /// Lee las bases adjuntas de la sesión de trabajo (SQLite) y abre de
    /// nuevo la sesión de metadatos para que las vea.
    async fn recordar_adjuntas(&self, c: &Arc<Conexion>) {
        let Ok(adjuntas) = c.trabajo.hacer(|s| Box::pin(async move { s.adjuntas().await })).await else { return };
        let cambia = {
            let mut a = c.adjuntas.lock().unwrap_or_else(|e| e.into_inner());
            let cambia = *a != adjuntas;
            *a = adjuntas;
            cambia
        };
        if cambia
            && !c.sesion_unica()
            && let Some(m) = c.metadatos.lock().await.take()
        {
            m.cerrar().await;
        }
    }

    /// `base`: la base en la que se ejecutó (con el criterio de
    /// [`Peticion::base`]), para volver a abrir la consulta en ella.
    fn anotar_historial(&self, perfil: &PerfilConexion, base: Option<String>, peticion: &Peticion, r: &Result<ResumenEjecucion>) {
        if peticion.origen == OrigenPeticion::Interna {
            return;
        }
        let (clase, duracion, filas, error) = match r {
            Ok(r) => (
                r.sentencias.first().map(|s| s.clase).unwrap_or(ClaseSentencia::Otra),
                r.duracion,
                Some(r.sentencias.iter().map(|s| s.afectadas.unwrap_or(s.devueltas)).sum()),
                r.sentencias.iter().find_map(|s| s.error.as_ref().map(|e| e.mensaje.clone())),
            ),
            Err(e) => (ClaseSentencia::Otra, Duration::ZERO, None, Some(e.to_string())),
        };
        let entrada = EntradaHistorial {
            fecha: chrono::Local::now(),
            conexion: perfil.id,
            nombre_conexion: perfil.nombre.clone(),
            base,
            sql: crate::sentencias::ocultar_claves(&peticion.sql),
            clase,
            duracion_ms: duracion.as_millis() as u64,
            filas,
            error,
            favorita: false,
        };
        let mut h = self.historial.lock().unwrap_or_else(|e| e.into_inner());
        if h.is_none() {
            match Historial::abrir(&self.config.rutas.historial(), self.config.maximo_historial) {
                Ok(x) => *h = Some(x),
                Err(e) => {
                    self.avisar(format!("No se puede guardar el historial: {e}"));
                    return;
                }
            }
        }
        if let Some(x) = h.as_ref()
            && x.anotar(&entrada).is_ok()
        {
            let _ = self.eventos.try_send(EventoServicio::Historial(entrada));
        }
    }

    /// Cierra una conexión (sesiones y túnel).
    async fn cerrar(&self, c: Arc<Conexion>) {
        c.trabajo.cerrar().await;
        if let Some(m) = c.metadatos.lock().await.take() {
            m.cerrar().await;
        }
        if let Some(t) = c.tunel.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t.cerrar();
        }
    }
}

/// Preguntas del túnel SSH convertidas en [`Pregunta`] para la interfaz.
struct InteraccionFachada {
    nucleo: std::sync::Weak<Nucleo>,
    perfil: PerfilConexion,
    tipo: TipoSecreto,
}

#[async_trait::async_trait]
impl InteraccionSsh for InteraccionFachada {
    async fn aceptar_host(&self, host: &str, puerto: u16, algoritmo: &str, huella: &str) -> bool {
        let Some(n) = self.nucleo.upgrade() else { return false };
        let (tx, rx) = oneshot::channel();
        let p = Pregunta::HostSsh { host: host.into(), puerto, algoritmo: algoritmo.into(), huella: huella.into(), respuesta: tx };
        if n.eventos.send(EventoServicio::Pregunta(p)).await.is_err() {
            return false;
        }
        rx.await.unwrap_or(false)
    }

    async fn pedir_secreto(&self, mensaje: &str) -> Option<Secreto> {
        let n = self.nucleo.upgrade()?;
        let (s, guardar) = n.preguntar(self.perfil.id, mensaje.to_string()).await.ok()?;
        let guardar = guardar && self.perfil.ssh.as_ref().is_some_and(|x| x.guardar_secreto);
        if guardar {
            let clave = ClaveSecreto { conexion: self.perfil.id, tipo: self.tipo };
            if let Err(e) = n.config.llavero.guardar(&clave, &crate::secretos::etiqueta(&self.perfil.nombre, self.tipo), &s).await {
                n.aviso_llavero(&e);
            }
        }
        Some(s)
    }
}

/// Pasa la sesión a la base `base` si está en otra (ver
/// [`Peticion::base`]). Si no puede, error: lo que se iba a ejecutar no se
/// ejecuta en otra base.
async fn asegurar_base(s: &mut dyn Sesion, base: Option<&str>) -> Result<()> {
    let Some(b) = base.filter(|b| !b.is_empty()) else { return Ok(()) };
    let actual = s.info().await?.base_de_trabajo();
    if actual.as_deref() == Some(b) {
        return Ok(());
    }
    let Some(a) = Ambito::de_trabajo(s.motor(), b) else { return Ok(()) };
    s.usar(&a).await
}

/// Comprobaciones de seguridad antes de ejecutar (ver la cabecera).
fn comprobar_peticion(perfil: &PerfilConexion, peticion: &Peticion) -> Result<()> {
    let d = perfil.motor.dialecto();
    // Aunque la petición vaya entera al servidor (`dividir = false`), se
    // comprueba cada sentencia: el servidor puede ejecutar varias.
    let lista = crate::sentencias::dividir(d, &peticion.sql);
    if peticion.origen == OrigenPeticion::Datos && lista.len() > 1 {
        return Err(Error::Interno("el filtro de la tabla debe ser una sola condición, sin punto y coma".into()));
    }
    let clases: Vec<ClaseSentencia> = lista.iter().map(|s| crate::sentencias::clasificar_seguro(d, &s.texto)).collect();
    if perfil.solo_lectura && clases.iter().zip(&lista).any(|(c, s)| !es_lectura_permitida(*c, &s.texto)) {
        return Err(Error::SoloLectura(perfil.nombre.clone()));
    }
    if peticion.confirmada {
        return Ok(());
    }
    let modifica = clases.iter().zip(&lista).any(|(c, s)| !es_lectura_permitida(*c, &s.texto));
    if perfil.confirma_todo() && modifica {
        return Err(Error::RequiereConfirmacion(format!(
            "la conexión «{}» es de {}: revise la sentencia antes de ejecutarla",
            perfil.nombre,
            perfil.entorno.nombre().to_lowercase()
        )));
    }
    for s in &lista {
        if let Some(motivo) = crate::sentencias::peligrosa(d, &s.texto) {
            return Err(Error::RequiereConfirmacion(motivo));
        }
    }
    Ok(())
}

/// En una conexión de solo lectura se permiten las lecturas, las
/// transacciones (salvo `READ WRITE`, que ya clasifica como modificación)
/// y unas pocas órdenes de sesión inofensivas (`USE`, `SHOW` y los `SET`
/// de [`crate::sentencias::set_inofensivo`]).
fn es_lectura_permitida(clase: ClaseSentencia, sql: &str) -> bool {
    match clase {
        ClaseSentencia::Lectura | ClaseSentencia::Transaccion => true,
        ClaseSentencia::Otra => match crate::sentencias::primera_palabra(sql).as_str() {
            "USE" | "SHOW" => true,
            "SET" => crate::sentencias::set_inofensivo(sql),
            _ => false,
        },
        _ => false,
    }
}

// ───────────────────────────── Servicio ─────────────────────────────

/// Servicio del motor.
pub struct Servicio {
    runtime: tokio::runtime::Runtime,
    nucleo: Arc<Nucleo>,
}

/// Futuro de una sesión: la orden recibe la sesión prestada.
type FuturoSesion<'a, T> = BoxFuture<'a, Result<T>>;

impl Servicio {
    /// Arranca el runtime. Devuelve el servicio y el canal de eventos
    /// globales (la interfaz lo escucha durante toda la vida de la app).
    pub fn iniciar(config: ConfigServicio) -> Result<(Servicio, async_channel::Receiver<EventoServicio>)> {
        crate::iniciar();
        let hilos = if config.hilos == 0 {
            std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4)
        } else {
            config.hilos
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(hilos)
            .thread_name("dbcontroler-motor")
            .enable_all()
            .build()?;
        let (tx, rx) = async_channel::unbounded();
        let nucleo = Arc::new(Nucleo {
            config,
            eventos: tx,
            runtime: runtime.handle().clone(),
            conexiones: Mutex::new(HashMap::new()),
            siguiente: AtomicU64::new(1),
            perfiles: tokio::sync::Mutex::new(()),
            historial: Mutex::new(None),
            llavero_avisado: AtomicBool::new(false),
        });
        Ok((Servicio { runtime, nucleo }, rx))
    }

    pub fn rutas(&self) -> &Rutas {
        &self.nucleo.config.rutas
    }

    /// Lanza un futuro en el runtime y devuelve su resultado como
    /// [`Pendiente`]. Base de todos los métodos.
    pub fn lanzar<T, F>(&self, f: F) -> Pendiente<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let (p, tx) = Pendiente::nuevo();
        self.runtime.spawn(async move {
            let _ = tx.send(f.await);
        });
        p
    }

    /// Ejecuta `f` en la sesión de trabajo de una conexión.
    fn en_trabajo<T, F>(&self, conexion: IdConexion, f: F) -> Pendiente<T>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a mut dyn Sesion) -> FuturoSesion<'a, T> + Send + 'static,
    {
        let c = self.nucleo.conexion(conexion);
        self.lanzar(async move { c?.trabajo.hacer(f).await })
    }

    /// Ejecuta `f` en la sesión de metadatos de una conexión.
    fn en_metadatos<T, F>(&self, conexion: IdConexion, f: F) -> Pendiente<T>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a mut dyn Sesion) -> FuturoSesion<'a, T> + Send + 'static,
    {
        let n = self.nucleo.clone();
        self.lanzar(async move {
            let c = n.conexion(conexion)?;
            let t = n.metadatos(&c).await?;
            t.hacer(f).await
        })
    }

    // ── Perfiles ──

    pub fn perfiles(&self) -> Pendiente<Vec<PerfilConexion>> {
        let n = self.nucleo.clone();
        self.lanzar(async move { Ok(n.cargar_perfiles()?.conexiones) })
    }

    /// Guarda el perfil y sus secretos (llavero) y devuelve la lista nueva.
    pub fn guardar_perfil(&self, perfil: PerfilConexion, secretos: SecretosPerfil) -> Pendiente<Vec<PerfilConexion>> {
        let n = self.nucleo.clone();
        self.lanzar(async move {
            if let Err(errores) = perfil.validar() {
                return Err(Error::Configuracion(errores.join(" ")));
            }
            let _cerrojo = n.perfiles.lock().await;
            let mut p = n.cargar_perfiles()?;
            let mut perfil = perfil;
            // Con «preguntar al conectar» la contraseña no se guarda nunca y
            // se borra la que hubiera.
            let mut secretos = secretos;
            if perfil.autenticacion == Autenticacion::Preguntar {
                secretos.base = Some(Secreto::new(""));
            }
            if perfil.ssh.as_ref().is_some_and(|x| !x.guardar_secreto) {
                secretos.ssh = Some(Secreto::new(""));
                secretos.frase_ssh = Some(Secreto::new(""));
            }
            for (tipo, s) in [(TipoSecreto::Base, secretos.base), (TipoSecreto::Ssh, secretos.ssh), (TipoSecreto::FraseSsh, secretos.frase_ssh)] {
                let Some(s) = s else { continue };
                let clave = ClaveSecreto { conexion: perfil.id, tipo };
                let r = if s.is_empty() {
                    n.config.llavero.borrar(&clave).await
                } else {
                    n.config.llavero.guardar(&clave, &crate::secretos::etiqueta(&perfil.nombre, tipo), &s).await
                };
                // Sin llavero (Hyprland sin gnome-keyring ni KWallet, por
                // ejemplo) el perfil se guarda igual y la contraseña se
                // preguntará al conectar.
                if let Err(e) = r
                    && !s.is_empty()
                {
                    match tipo {
                        TipoSecreto::Base => perfil.autenticacion = Autenticacion::Preguntar,
                        _ => {
                            if let Some(ssh) = perfil.ssh.as_mut() {
                                ssh.guardar_secreto = false;
                            }
                        }
                    }
                    n.aviso_llavero(&e);
                }
            }
            p.poner(perfil);
            p.guardar()?;
            Ok(p.conexiones)
        })
    }

    /// Borra el perfil y sus secretos.
    pub fn borrar_perfil(&self, id: Uuid) -> Pendiente<Vec<PerfilConexion>> {
        let n = self.nucleo.clone();
        self.lanzar(async move {
            let _cerrojo = n.perfiles.lock().await;
            let mut p = n.cargar_perfiles()?;
            p.quitar(id);
            p.guardar()?;
            if let Err(e) = n.config.llavero.borrar_perfil(id).await {
                n.aviso_llavero(&e);
            }
            Ok(p.conexiones)
        })
    }

    /// Prueba sin guardar (con los secretos del formulario o del llavero).
    pub fn probar(&self, perfil: PerfilConexion, secretos: SecretosPerfil) -> Pendiente<InfoServidor> {
        let n = self.nucleo.clone();
        self.lanzar(async move {
            let r = n.resolver(&perfil, secretos).await?;
            let ctrl = crate::motores::controlador(perfil.motor);
            let info = ctrl.probar(&r.destino).await;
            if let Some(t) = r.tunel {
                t.cerrar();
            }
            info
        })
    }

    /// Importa conexiones de DBeaver (sin guardarlas: la interfaz enseña
    /// la lista para elegir y después llama a `guardar_perfil`).
    pub fn importar_dbeaver(&self, ruta: std::path::PathBuf, con_contrasenas: bool) -> Pendiente<crate::dbeaver::ImportacionDbeaver> {
        self.lanzar(async move {
            tokio::task::spawn_blocking(move || crate::dbeaver::leer(&ruta, con_contrasenas))
                .await
                .map_err(|e| Error::Interno(e.to_string()))?
        })
    }

    // ── Conexiones ──

    /// Abre la conexión de un perfil (túnel SSH, secretos, sesión de trabajo).
    pub fn abrir(&self, perfil: Uuid) -> Pendiente<ConexionAbierta> {
        let n = self.nucleo.clone();
        self.lanzar(async move {
            let perfil = n.perfil(perfil)?;
            let r = n.resolver(&perfil, SecretosPerfil::default()).await?;
            let ctrl = crate::motores::controlador(perfil.motor);
            let mut sesion = ctrl.conectar(&r.destino).await?;
            let info = sesion.info().await?;
            let id = IdConexion(n.siguiente.fetch_add(1, Ordering::SeqCst));
            let trabajo = TareaSesion::lanzar(&n.runtime, sesion, id, n.eventos.clone());
            let c = Arc::new(Conexion {
                perfil: perfil.clone(),
                destino: Mutex::new(r.destino),
                info: Mutex::new(info.clone()),
                trabajo,
                metadatos: tokio::sync::Mutex::new(None),
                tunel: Mutex::new(r.tunel),
                ambito: Mutex::new(None),
                adjuntas: Mutex::new(Vec::new()),
            });
            n.conexiones.lock().unwrap_or_else(|e| e.into_inner()).insert(id, c);
            Ok(ConexionAbierta { id, perfil, info })
        })
    }

    pub fn cerrar(&self, conexion: IdConexion) -> Pendiente<()> {
        let n = self.nucleo.clone();
        self.lanzar(async move {
            let c = n.conexiones.lock().unwrap_or_else(|e| e.into_inner()).remove(&conexion);
            if let Some(c) = c {
                n.cerrar(c).await;
            }
            Ok(())
        })
    }

    /// Vuelve a abrir tras perderse (conserva el id).
    pub fn reconectar(&self, conexion: IdConexion) -> Pendiente<InfoServidor> {
        let n = self.nucleo.clone();
        self.lanzar(async move {
            let c = n.conexion(conexion)?;
            let secretos = SecretosPerfil { base: c.destino().contrasena.clone(), ..Default::default() };
            let r = n.resolver(&c.perfil, secretos).await?;
            *c.destino.lock().unwrap_or_else(|e| e.into_inner()) = r.destino;
            if let Some(viejo) = std::mem::replace(&mut *c.tunel.lock().unwrap_or_else(|e| e.into_inner()), r.tunel) {
                viejo.cerrar();
            }
            // La base en la que estaba la sesión (la del último USE o la que
            // pidió la última pestaña): la sesión nueva vuelve a ella, para
            // que lo siguiente que se ejecute no caiga en la base del perfil.
            let previa = c.info.lock().unwrap_or_else(|e| e.into_inner()).base_de_trabajo();
            let mut s = n.sesion_nueva(&c).await?;
            let mut info = s.info().await?;
            if let Some(b) = previa.filter(|b| Some(b) != info.base_de_trabajo().as_ref())
                && let Some(a) = Ambito::de_trabajo(c.perfil.motor, &b)
            {
                match s.usar(&a).await {
                    Ok(()) => info = s.info().await?,
                    Err(e) => n.avisar(format!(
                        "Se ha reconectado, pero no se ha podido volver a la base «{b}» ({e}): la sesión está en «{}».",
                        info.base_de_trabajo().unwrap_or_default()
                    )),
                }
            }
            c.trabajo.cola.send(Mensaje::Reemplazar(s)).map_err(|_| Error::SesionCerrada)?;
            if let Some(m) = c.metadatos.lock().await.take() {
                m.cerrar().await;
            }
            *c.info.lock().unwrap_or_else(|e| e.into_inner()) = info.clone();
            Ok(info)
        })
    }

    pub fn usar(&self, conexion: IdConexion, ambito: Ambito) -> Pendiente<()> {
        let n = self.nucleo.clone();
        self.lanzar(async move {
            let c = n.conexion(conexion)?;
            let a = ambito.clone();
            c.trabajo.hacer(move |s| Box::pin(async move { s.usar(&a).await })).await?;
            if !c.sesion_unica() {
                let m = c.metadatos.lock().await.clone();
                if let Some(m) = m {
                    let a = ambito.clone();
                    m.hacer(move |s| Box::pin(async move { s.usar(&a).await })).await?;
                }
            }
            *c.ambito.lock().unwrap_or_else(|e| e.into_inner()) = Some(ambito);
            Ok(())
        })
    }

    // ── Ejecución ──

    /// Ejecuta en la sesión de trabajo. `cupo`: filas antes de esperar
    /// (la interfaz usa 1000 en el editor y [`Cupo::ilimitado`] al
    /// exportar).
    pub fn ejecutar(&self, conexion: IdConexion, peticion: Peticion, cupo: Cupo) -> Ejecucion {
        let capacidad = self.nucleo.config.capacidad_eventos.max(1);
        let (tx, rx) = async_channel::bounded(capacidad);
        let control = Control::new(cupo.clone());
        let cancelacion = control.cancelacion.clone();
        let c = match self.nucleo.conexion(conexion) {
            Ok(c) => c,
            Err(e) => return Ejecucion { eventos: rx, cancelacion, cupo, fin: Pendiente::listo(Err(e)) },
        };
        let n = self.nucleo.clone();
        let fin = self.lanzar(async move {
            // Dividir y clasificar un script grande lleva su tiempo: se hace
            // fuera del hilo de la interfaz.
            let (perfil, p) = (c.perfil.clone(), peticion.clone());
            tokio::task::spawn_blocking(move || comprobar_peticion(&perfil, &p))
                .await
                .map_err(|e| Error::Interno(format!("comprobación interrumpida: {e}")))??;
            let p = peticion.clone();
            let r = c
                .trabajo
                .hacer(move |s| {
                    Box::pin(async move {
                        // Primero, a la base pedida: si no se puede, no se
                        // ejecuta (nunca en otra base con una tabla del
                        // mismo nombre).
                        if let Err(e) = asegurar_base(s, p.base.as_deref()).await {
                            drop(tx);
                            return Err(e);
                        }
                        let inicio = s.info().await.ok();
                        let mut r = s.ejecutar(&p, &tx, &control).await;
                        drop(tx);
                        let fin = s.info().await.ok();
                        if let Ok(r) = r.as_mut() {
                            r.base = fin.as_ref().and_then(InfoServidor::base_de_trabajo);
                        }
                        Ok((r, inicio, fin))
                    })
                })
                .await;
            let (r, inicio) = match r {
                Ok((r, inicio, fin)) => {
                    // La conexión recuerda dónde ha quedado la sesión de
                    // trabajo (para reconectar en la misma base).
                    if let Some(f) = fin {
                        let mut i = c.info.lock().unwrap_or_else(|e| e.into_inner());
                        i.base_actual = f.base_actual;
                        i.esquema_actual = f.esquema_actual;
                    }
                    (r, inicio)
                }
                Err(e) => (Err(e), None),
            };
            if let Err(e @ (Error::Conexion(_) | Error::Inalcanzable(_) | Error::SesionCerrada)) = &r {
                let _ = n.eventos.try_send(EventoServicio::ConexionPerdida { conexion, error: e.to_string() });
            }
            // SQLite: las bases adjuntas con ATTACH se recuerdan para las
            // demás sesiones (metadatos, trabajos, reconexión).
            if c.perfil.motor == crate::Motor::Sqlite && peticion.sql.to_ascii_uppercase().contains("TACH") {
                n.recordar_adjuntas(&c).await;
            }
            let base = inicio.as_ref().and_then(InfoServidor::base_de_trabajo).or_else(|| peticion.base.clone());
            n.anotar_historial(&c.perfil, base, &peticion, &r);
            r
        });
        Ejecucion { eventos: rx, cancelacion, cupo, fin }
    }

    pub fn empezar(&self, conexion: IdConexion, aislamiento: Option<Aislamiento>) -> Pendiente<()> {
        self.en_trabajo(conexion, move |s| Box::pin(async move { s.empezar(aislamiento).await }))
    }
    pub fn confirmar(&self, conexion: IdConexion) -> Pendiente<()> {
        self.en_trabajo(conexion, |s| Box::pin(async move { s.confirmar().await }))
    }
    pub fn deshacer(&self, conexion: IdConexion) -> Pendiente<()> {
        self.en_trabajo(conexion, |s| Box::pin(async move { s.deshacer().await }))
    }
    /// Plan de una sentencia, en la base `base` (la de la pestaña).
    pub fn plan(&self, conexion: IdConexion, sql: String, analizar: bool, base: Option<String>) -> Pendiente<Plan> {
        if let Ok(c) = self.nucleo.conexion(conexion) {
            let d = c.perfil.motor.dialecto();
            // EXPLAIN de una sola sentencia: con varias, el servidor
            // ejecutaría las siguientes sin pasar por ninguna comprobación.
            if crate::sentencias::dividir(d, &sql).len() > 1 {
                return Pendiente::listo(Err(Error::Interno("el plan se pide de una sola sentencia: seleccione solo una".into())));
            }
            let clase = crate::sentencias::clasificar_seguro(d, &sql);
            if analizar && c.perfil.solo_lectura && !crate::sentencias::es_lectura(clase) {
                return Pendiente::listo(Err(Error::SoloLectura(c.perfil.nombre.clone())));
            }
        }
        self.en_trabajo(conexion, move |s| {
            Box::pin(async move {
                asegurar_base(s, base.as_deref()).await?;
                s.plan(&sql, analizar).await
            })
        })
    }
    /// Aplica los cambios de la cuadrícula (pide confirmación en
    /// producción igual que `ejecutar`: `confirmado`).
    pub fn aplicar(&self, conexion: IdConexion, lote: LoteCambios, confirmado: bool) -> Pendiente<ResultadoCambios> {
        match self.nucleo.conexion(conexion) {
            Ok(c) if c.perfil.solo_lectura => return Pendiente::listo(Err(Error::SoloLectura(c.perfil.nombre.clone()))),
            Ok(c) if c.perfil.confirma_todo() && !confirmado => {
                return Pendiente::listo(Err(Error::RequiereConfirmacion(format!(
                    "la conexión «{}» es de {}: revise los cambios antes de guardarlos",
                    c.perfil.nombre,
                    c.perfil.entorno.nombre().to_lowercase()
                ))));
            }
            _ => {}
        }
        self.en_trabajo(conexion, move |s| Box::pin(async move { s.aplicar(&lote).await }))
    }

    // ── Metadatos (sesión de metadatos) ──

    pub fn bases_de_datos(&self, conexion: IdConexion) -> Pendiente<Vec<BaseDatos>> {
        self.en_metadatos(conexion, |s| Box::pin(async move { s.bases_de_datos().await }))
    }
    pub fn esquemas(&self, conexion: IdConexion, base: Option<String>) -> Pendiente<Vec<Esquema>> {
        self.en_metadatos(conexion, move |s| Box::pin(async move { s.esquemas(base.as_deref()).await }))
    }
    pub fn objetos(&self, conexion: IdConexion, ambito: Ambito, tipos: Vec<TipoObjeto>) -> Pendiente<Vec<ObjetoResumen>> {
        self.en_metadatos(conexion, move |s| Box::pin(async move { s.objetos(&ambito, &tipos).await }))
    }
    pub fn detalle_tabla(&self, conexion: IdConexion, objeto: RefObjeto) -> Pendiente<DetalleTabla> {
        self.en_metadatos(conexion, move |s| Box::pin(async move { s.detalle_tabla(&objeto).await }))
    }
    pub fn detalle_rutina(&self, conexion: IdConexion, objeto: RefObjeto) -> Pendiente<DetalleRutina> {
        self.en_metadatos(conexion, move |s| Box::pin(async move { s.detalle_rutina(&objeto).await }))
    }
    pub fn detalle_secuencia(&self, conexion: IdConexion, objeto: RefObjeto) -> Pendiente<DetalleSecuencia> {
        self.en_metadatos(conexion, move |s| Box::pin(async move { s.detalle_secuencia(&objeto).await }))
    }
    pub fn ddl(&self, conexion: IdConexion, objeto: RefObjeto) -> Pendiente<String> {
        self.en_metadatos(conexion, move |s| Box::pin(async move { s.ddl(&objeto).await }))
    }

    /// Catálogo del asistente (se guarda en caché en disco y se devuelve
    /// primero el de caché si `rapido`).
    pub fn catalogo(&self, conexion: IdConexion, ambito: Ambito, rapido: bool) -> Pendiente<Arc<Catalogo>> {
        let n = self.nucleo.clone();
        self.lanzar(async move {
            let c = n.conexion(conexion)?;
            let ruta = ruta_catalogo(&n.config.rutas, c.perfil.id, &ambito);
            let leer = async |n: Arc<Nucleo>, c: Arc<Conexion>, ambito: Ambito, ruta: std::path::PathBuf| -> Result<Arc<Catalogo>> {
                let t = n.metadatos(&c).await?;
                let cat = t.hacer(move |s| Box::pin(async move { s.catalogo(&ambito).await })).await?;
                if let Ok(json) = serde_json::to_vec(&cat) {
                    let _ = crate::rutas::escribir_atomico(&ruta, &json);
                }
                Ok(Arc::new(cat))
            };
            if rapido
                && let Ok(b) = std::fs::read(&ruta)
                && let Ok(cat) = serde_json::from_slice::<Catalogo>(&b)
            {
                // El de la caché ahora; el nuevo se guarda para la próxima vez.
                let (n2, c2, a2, r2) = (n.clone(), c.clone(), ambito.clone(), ruta.clone());
                n.runtime.spawn(async move {
                    let _ = leer(n2, c2, a2, r2).await;
                });
                return Ok(Arc::new(cat));
            }
            leer(n, c, ambito, ruta).await
        })
    }

    pub fn contar_filas(&self, conexion: IdConexion, objeto: RefObjeto) -> (Pendiente<u64>, Cancelacion) {
        let control = Control::new(Cupo::ilimitado());
        let cancelacion = control.cancelacion.clone();
        let p = self.en_metadatos(conexion, move |s| Box::pin(async move { s.contar_filas(&objeto, &control).await }));
        (p, cancelacion)
    }

    // ── Trabajos ──

    /// Lanza un trabajo en una sesión propia (o en la de trabajo si la
    /// base no admite más conexiones), en la base `base` (con el criterio de
    /// [`Peticion::base`]; `None` = la de la conexión).
    fn trabajo<T, F>(&self, conexion: IdConexion, base: Option<String>, f: F) -> Trabajo<T>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(&'a mut dyn Sesion, crate::trabajos::Avance, Cancelacion) -> FuturoSesion<'a, T> + Send + 'static,
    {
        let (tx, rx) = async_channel::bounded(64);
        let cancelacion = Cancelacion::new();
        let cancelar = cancelacion.clone();
        let n = self.nucleo.clone();
        let fin = self.lanzar(async move {
            let c = n.conexion(conexion)?;
            if c.sesion_unica() {
                return c.trabajo.hacer(move |s| f(s, tx, cancelar)).await;
            }
            let mut s = n.sesion_nueva(&c).await?;
            if let Err(e) = asegurar_base(s.as_mut(), base.as_deref()).await {
                let _ = s.cerrar().await;
                return Err(e);
            }
            let r = f(s.as_mut(), tx, cancelar).await;
            let _ = s.cerrar().await;
            r
        });
        Trabajo { progreso: rx, cancelacion, fin }
    }

    /// Exporta a un archivo. `base`: la base en la que se ejecuta la
    /// consulta (la de la pestaña); con una tabla, la de la tabla.
    pub fn exportar(
        &self,
        conexion: IdConexion,
        origen: OrigenExportacion,
        opciones: OpcionesExportacion,
        destino: std::path::PathBuf,
        base: Option<String>,
    ) -> Trabajo<u64> {
        let base = match (&origen, self.nucleo.conexion(conexion)) {
            (OrigenExportacion::Tabla(o), Ok(c)) => o.base_de_trabajo(c.perfil.motor).or(base),
            _ => base,
        };
        self.trabajo(conexion, base, move |s, p, c| Box::pin(crate::trabajos::exportar(s, origen, opciones, destino, p, c)))
    }
    pub fn importar(&self, conexion: IdConexion, plan: PlanImportacion) -> Trabajo<InformeImportacion> {
        if let Ok(c) = self.nucleo.conexion(conexion)
            && c.perfil.solo_lectura
        {
            let (_, rx) = async_channel::bounded(1);
            return Trabajo { progreso: rx, cancelacion: Cancelacion::new(), fin: Pendiente::listo(Err(Error::SoloLectura(c.perfil.nombre.clone()))) };
        }
        let base = self.nucleo.conexion(conexion).ok().and_then(|c| {
            let destino = RefObjeto {
                base: plan.destino.base.clone(),
                esquema: plan.destino.esquema.clone(),
                nombre: plan.destino.nombre.clone(),
                tipo: TipoObjeto::Tabla,
            };
            destino.base_de_trabajo(c.perfil.motor)
        });
        self.trabajo(conexion, base, move |s, p, c| Box::pin(crate::trabajos::importar(s, plan, p, c)))
    }
    /// Vuelca a SQL los objetos de `opciones` (en la base del primero) o,
    /// sin objetos, la base `opciones.base`.
    pub fn volcar(&self, conexion: IdConexion, opciones: OpcionesVolcado) -> Trabajo<InformeVolcado> {
        let base = match (opciones.objetos.first(), self.nucleo.conexion(conexion)) {
            (Some(o), Ok(c)) => o.base_de_trabajo(c.perfil.motor).or(opciones.base.clone()),
            _ => opciones.base.clone(),
        };
        self.trabajo(conexion, base, move |s, p, c| Box::pin(crate::trabajos::volcar(s, opciones, p, c)))
    }
    pub fn restaurar(&self, conexion: IdConexion, opciones: OpcionesRestauracion) -> Trabajo<InformeVolcado> {
        if let Ok(c) = self.nucleo.conexion(conexion)
            && c.perfil.solo_lectura
        {
            let (_, rx) = async_channel::bounded(1);
            return Trabajo { progreso: rx, cancelacion: Cancelacion::new(), fin: Pendiente::listo(Err(Error::SoloLectura(c.perfil.nombre.clone()))) };
        }
        let base = opciones.base.clone();
        self.trabajo(conexion, base, move |s, p, c| Box::pin(crate::trabajos::restaurar(s, opciones, p, c)))
    }

    // ── Historial y scripts ──

    pub fn historial(&self, filtro: FiltroHistorial) -> Pendiente<Vec<EntradaHistorial>> {
        let n = self.nucleo.clone();
        self.lanzar(async move {
            let mut h = n.historial.lock().unwrap_or_else(|e| e.into_inner());
            if h.is_none() {
                *h = Some(Historial::abrir(&n.config.rutas.historial(), n.config.maximo_historial)?);
            }
            h.as_ref().expect("recién abierto").buscar(&filtro)
        })
    }

    /// Cierra todas las conexiones (deshaciendo transacciones abiertas) y
    /// para el runtime. La interfaz pregunta antes si hay transacciones
    /// abiertas.
    pub fn apagar(self) {
        let n = self.nucleo.clone();
        let todas: Vec<Arc<Conexion>> = n.conexiones.lock().unwrap_or_else(|e| e.into_inner()).drain().map(|(_, c)| c).collect();
        let cerrar = async move {
            for c in todas {
                n.cerrar(c).await;
            }
        };
        let _ = self.runtime.block_on(async { tokio::time::timeout(Duration::from_secs(5), cerrar).await });
        self.nucleo.eventos.close();
        self.runtime.shutdown_timeout(Duration::from_secs(3));
    }
}

/// Archivo de la caché del catálogo de un perfil y un ámbito.
fn ruta_catalogo(rutas: &Rutas, perfil: Uuid, ambito: &Ambito) -> std::path::PathBuf {
    let limpio = |s: &str| s.chars().map(|c| if c.is_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect::<String>();
    let sufijo = match ambito {
        Ambito::Servidor => String::new(),
        Ambito::Base(b) => format!("-{}", limpio(b)),
        Ambito::Esquema { base, esquema } => format!("-{}-{}", limpio(base.as_deref().unwrap_or("")), limpio(esquema)),
    };
    rutas.catalogos().join(format!("{perfil}{sufijo}.json"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secretos::LlaveroMemoria;

    #[test]
    fn lanzar_y_esperar() {
        let d = tempfile::tempdir().unwrap();
        let config = ConfigServicio {
            rutas: Rutas::en(d.path()),
            llavero: Arc::new(LlaveroMemoria::new()),
            hilos: 2,
            capacidad_eventos: 16,
            maximo_historial: 1000,
        };
        let (s, _eventos) = Servicio::iniciar(config).unwrap();
        let p = s.lanzar(async {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            Ok(41 + 1)
        });
        assert_eq!(p.esperar_bloqueando().unwrap(), 42);
        assert!(Pendiente::<u8>::listo(Err(Error::Cancelado)).esperar_bloqueando().is_err());
        s.apagar();
    }

    #[test]
    fn seguridad_de_la_fachada() {
        let mut p = PerfilConexion::nuevo("Tienda", crate::Motor::Postgres);
        assert!(comprobar_peticion(&p, &Peticion::new("SELECT 1; UPDATE t SET a = 1 WHERE id = 2")).is_ok());
        assert!(matches!(comprobar_peticion(&p, &Peticion::new("DELETE FROM t")), Err(Error::RequiereConfirmacion(_))));
        let mut confirmada = Peticion::new("DELETE FROM t");
        confirmada.confirmada = true;
        assert!(comprobar_peticion(&p, &confirmada).is_ok());
        p.entorno = crate::perfil::Entorno::Produccion;
        assert!(matches!(comprobar_peticion(&p, &Peticion::new("UPDATE t SET a = 1 WHERE id = 2")), Err(Error::RequiereConfirmacion(_))));
        assert!(comprobar_peticion(&p, &Peticion::new("SELECT 1")).is_ok());
        p.solo_lectura = true;
        assert!(matches!(comprobar_peticion(&p, &confirmada), Err(Error::SoloLectura(_))));
        assert!(comprobar_peticion(&p, &Peticion::new("BEGIN; SELECT 1; SET search_path = x; COMMIT")).is_ok());
        // SET que quitan protecciones o cambian contraseñas: no.
        for sql in ["SET default_transaction_read_only = off", "SET PASSWORD = PASSWORD('x')", "SET GLOBAL read_only = 0", "BEGIN READ WRITE"] {
            assert!(matches!(comprobar_peticion(&p, &Peticion::new(sql)), Err(Error::SoloLectura(_))), "{sql}");
        }
        p.solo_lectura = false;
        assert!(matches!(comprobar_peticion(&p, &Peticion::new("SET PASSWORD = PASSWORD('x')")), Err(Error::RequiereConfirmacion(_))));
        // Sin dividir (pestaña Datos): se comprueba cada sentencia y el
        // filtro no puede llevar varias.
        let mut filtro = Peticion::new("SELECT * FROM t WHERE 1=1; DELETE FROM t WHERE a = 1");
        filtro.dividir = false;
        filtro.origen = OrigenPeticion::Datos;
        assert!(comprobar_peticion(&p, &filtro).is_err());
        filtro.origen = OrigenPeticion::Editor;
        assert!(matches!(comprobar_peticion(&p, &filtro), Err(Error::RequiereConfirmacion(_))));
        // SQL Server: lotes sin punto y coma.
        let mut m = PerfilConexion::nuevo("Ventas", crate::Motor::SqlServer);
        m.entorno = crate::perfil::Entorno::Produccion;
        assert!(matches!(comprobar_peticion(&m, &Peticion::new("SELECT 1\nDELETE FROM clientes")), Err(Error::RequiereConfirmacion(_))));
        m.solo_lectura = true;
        assert!(matches!(comprobar_peticion(&m, &Peticion::new("SELECT 1 DROP TABLE clientes")), Err(Error::SoloLectura(_))));
    }
}
