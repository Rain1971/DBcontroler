//! Traits comunes de los controladores.
//!
//! * [`Controlador`]: uno por motor, sin estado; abre sesiones.
//! * [`Sesion`]: una conexión viva al servidor. Un solo dueño a la vez
//!   (`&mut self`): la fachada la guarda en una tarea propia que atiende las
//!   órdenes en cola, así nunca hay dos consultas a la vez sobre la misma
//!   conexión.
//! * [`CanceladorServidor`]: pide al servidor que pare la consulta en
//!   curso de una sesión desde fuera de ella (otra conexión o una señal).
//!
//! Para añadir un motor: implementar los tres y registrarlo en
//! [`crate::motores::controlador`].

use std::sync::Arc;

use async_trait::async_trait;
use dbcontroler_sql::{Catalogo, Dialecto};

use crate::edicion::{LoteCambios, ResultadoCambios};
use crate::ejecucion::{Aislamiento, Control, Peticion, ResumenEjecucion, Salida};
use crate::introspeccion::{
    Ambito, BaseDatos, DetalleRutina, DetalleSecuencia, DetalleTabla, Esquema, InfoServidor, ObjetoResumen, RefObjeto,
    TipoObjeto,
};
use crate::perfil::PerfilConexion;
use crate::plan::Plan;
use crate::secretos::Secreto;
use crate::valor::Motor;
use crate::Result;

/// Todo lo necesario para conectar, ya resuelto por la fachada: el perfil,
/// la contraseña (del llavero o preguntada) y, si hay túnel SSH, el puerto
/// local que sustituye a host y puerto.
#[derive(Debug, Clone)]
pub struct DestinoConexion {
    pub perfil: PerfilConexion,
    pub contrasena: Option<Secreto>,
    /// `(host, puerto)` efectivos (el túnel los cambia a 127.0.0.1:n).
    pub host: String,
    pub puerto: Option<u16>,
    /// Nombre de la aplicación que ve el servidor (`application_name`,
    /// `program_name`).
    pub nombre_aplicacion: String,
}

impl DestinoConexion {
    /// Destino directo (sin túnel).
    pub fn directo(perfil: PerfilConexion, contrasena: Option<Secreto>) -> Self {
        let host = perfil.host.clone();
        let puerto = perfil.puerto_efectivo();
        DestinoConexion { perfil, contrasena, host, puerto, nombre_aplicacion: "DBcontroler".into() }
    }
}

/// Controlador de un motor.
#[async_trait]
pub trait Controlador: Send + Sync {
    fn motor(&self) -> Motor;

    /// Abre una sesión nueva. Debe respetar `perfil.espera_conexion_s`,
    /// las opciones TLS y `autocommit`.
    async fn conectar(&self, destino: &DestinoConexion) -> Result<Box<dyn Sesion>>;

    /// Prueba la conexión («Probar» del formulario): conecta, lee
    /// [`InfoServidor`] y cierra.
    async fn probar(&self, destino: &DestinoConexion) -> Result<InfoServidor> {
        let mut s = self.conectar(destino).await?;
        let info = s.info().await;
        s.cerrar().await?;
        info
    }
}

/// Conexión viva.
#[async_trait]
pub trait Sesion: Send {
    fn motor(&self) -> Motor;

    fn dialecto(&self) -> Dialecto {
        self.motor().dialecto()
    }

    /// Versión, usuario, base actual… (se cachea tras conectar).
    async fn info(&mut self) -> Result<InfoServidor>;

    /// Cambia la base o el esquema por defecto (`USE`, `SET search_path`,
    /// reconexión en PostgreSQL, que no permite cambiar de base en la misma
    /// conexión).
    async fn usar(&mut self, ambito: &Ambito) -> Result<()>;

    /// Ejecuta una petición enviando los eventos por `salida`. Debe:
    /// dividir el script si se pide, enviar lotes de `tamano_lote` filas,
    /// respetar el cupo y la cancelación, medir tiempos por sentencia y
    /// convertir cada tipo a [`crate::Valor`] sin perder información.
    /// El `Err` es solo para fallos de la conexión; los errores de las
    /// sentencias van en su `ResumenSentencia`.
    async fn ejecutar(&mut self, peticion: &Peticion, salida: &Salida, control: &Control) -> Result<ResumenEjecucion>;

    /// Cancelador para usar desde fuera mientras `ejecutar` está en curso.
    fn cancelador(&self) -> Option<Arc<dyn CanceladorServidor>>;

    // ── Transacciones ──

    async fn empezar(&mut self, aislamiento: Option<Aislamiento>) -> Result<()>;
    async fn confirmar(&mut self) -> Result<()>;
    async fn deshacer(&mut self) -> Result<()>;
    fn en_transaccion(&self) -> bool;

    // ── Introspección ──

    async fn bases_de_datos(&mut self) -> Result<Vec<BaseDatos>>;
    /// Esquemas de una base (`None` = la actual).
    async fn esquemas(&mut self, base: Option<&str>) -> Result<Vec<Esquema>>;
    /// Objetos de los tipos pedidos en el ámbito (lista ligera para el
    /// árbol; incluye filas aproximadas y tamaños si son baratos).
    async fn objetos(&mut self, ambito: &Ambito, tipos: &[TipoObjeto]) -> Result<Vec<ObjetoResumen>>;
    async fn detalle_tabla(&mut self, objeto: &RefObjeto) -> Result<DetalleTabla>;
    async fn detalle_rutina(&mut self, objeto: &RefObjeto) -> Result<DetalleRutina>;
    async fn detalle_secuencia(&mut self, objeto: &RefObjeto) -> Result<DetalleSecuencia>;
    /// DDL completo del objeto (CREATE con índices, restricciones,
    /// comentarios y permisos si se pueden leer).
    async fn ddl(&mut self, objeto: &RefObjeto) -> Result<String>;
    /// Catálogo del asistente para el ámbito, en pocas consultas (no una
    /// por tabla): tablas, columnas, claves y filas aproximadas.
    async fn catalogo(&mut self, ambito: &Ambito) -> Result<Catalogo>;
    /// Número exacto de filas (`SELECT count(*)`), cancelable.
    async fn contar_filas(&mut self, objeto: &RefObjeto, control: &Control) -> Result<u64>;

    // ── Otros ──

    /// Plan de ejecución. Con `analizar`, la sentencia se ejecuta de verdad
    /// (dentro de una transacción que se deshace si modifica datos).
    async fn plan(&mut self, sql: &str, analizar: bool) -> Result<Plan>;

    /// Aplica un lote de cambios de la cuadrícula en una transacción (o en
    /// la abierta, si la hay). Comprueba que cada sentencia afecta a las
    /// filas esperadas.
    async fn aplicar(&mut self, lote: &LoteCambios) -> Result<ResultadoCambios>;

    /// ¿Sigue viva? (`SELECT 1` con tiempo límite corto.)
    async fn viva(&mut self) -> bool;

    /// Bases adjuntas a la sesión con ATTACH (SQLite): nombre y archivo.
    /// Son de cada conexión: la fachada las repite en las demás sesiones.
    async fn adjuntas(&mut self) -> Result<Vec<(String, String)>> {
        Ok(Vec::new())
    }

    /// Adjunta las bases de [`Sesion::adjuntas`] de otra sesión.
    async fn adjuntar(&mut self, _bases: &[(String, String)]) -> Result<()> {
        Ok(())
    }

    /// Cierra la conexión (deshaciendo la transacción abierta).
    async fn cerrar(self: Box<Self>) -> Result<()>;
}

/// Pide al servidor que pare la consulta en curso de una sesión.
#[async_trait]
pub trait CanceladorServidor: Send + Sync {
    async fn cancelar(&self) -> Result<()>;
}
