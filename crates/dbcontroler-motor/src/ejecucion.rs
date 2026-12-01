//! Ejecución de consultas en streaming.
//!
//! Una [`Peticion`] puede ser un script con varias sentencias; cada una
//! puede devolver varios conjuntos de resultados (procedimientos de SQL
//! Server y MySQL). El controlador envía [`EventoEjecucion`] por un canal
//! acotado (si la interfaz no da abasto, el controlador espera), en lotes
//! de [`Peticion::tamano_lote`] filas.
//!
//! El [`Control`] permite:
//!
//! * Cancelar ([`Cancelacion`]): el controlador deja de leer y pide al
//!   servidor que pare (`pg_cancel_backend`, `KILL QUERY`, `attention` de
//!   TDS, `sqlite3_interrupt`), sin cerrar la sesión.
//! * Leer por tramos ([`Cupo`]): con un cupo de 1000 filas, el controlador
//!   lee 1000 y espera con el cursor abierto hasta que la interfaz pide más
//!   («Cargar 1000 más» o al llegar al final del desplazamiento) o lo
//!   cierra (entonces el conjunto queda marcado como incompleto).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dbcontroler_sql::validacion::ClaseSentencia;
use dbcontroler_sql::{Posicion, Rango};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::valor::{Columna, Fila, Valor};

/// Qué hacer si falla una sentencia de un script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AlFallar {
    /// Parar (y, si había transacción implícita del script, deshacerla).
    #[default]
    Detener,
    /// Seguir con la siguiente.
    Continuar,
}

/// Mensaje del error con el que termina una sentencia cancelada por el
/// usuario (la interfaz lo distingue de un error del servidor).
pub const MENSAJE_CANCELADA: &str = "consulta cancelada por el usuario";

/// De dónde viene la petición (para el historial y las confirmaciones).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum OrigenPeticion {
    /// El editor SQL.
    #[default]
    Editor,
    /// La pestaña de datos de una tabla (filtro y orden de la cuadrícula).
    Datos,
    /// El constructor visual o el asistente guiado.
    Constructor,
    /// Lo que DBcontroler lanza por su cuenta (introspección, recuentos):
    /// no va al historial.
    Interna,
}

/// Petición de ejecución.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Peticion {
    /// SQL: una sentencia o un script.
    pub sql: String,
    /// Dividir en sentencias con [`dbcontroler_sql::lexico::dividir_sentencias`]
    /// (si no, se envía tal cual como un único lote).
    pub dividir: bool,
    /// Parámetros posicionales (solo sin `dividir`).
    pub parametros: Vec<Valor>,
    /// Filas por lote enviado a la interfaz.
    pub tamano_lote: usize,
    /// Textos y binarios más largos se recortan a [`Valor::Recortado`]
    /// (0 = nunca).
    pub max_bytes_celda: usize,
    pub al_fallar: AlFallar,
    /// Tiempo máximo por sentencia.
    pub tiempo_limite: Option<Duration>,
    /// El usuario ya ha confirmado (producción o sentencias peligrosas).
    pub confirmada: bool,
    pub origen: OrigenPeticion,
    /// Base en la que debe ejecutarse (la de la pestaña o la del objeto):
    /// antes de ejecutar, la fachada pasa a ella la sesión de trabajo si
    /// está en otra (USE en SQL Server, MySQL y MariaDB; otra conexión en
    /// PostgreSQL) y, si no puede, no ejecuta. En MySQL y MariaDB es el
    /// esquema; en SQLite no se usa. `None` = donde esté la sesión.
    #[serde(default)]
    pub base: Option<String>,
}

impl Peticion {
    /// Petición con los valores por defecto de la interfaz.
    pub fn new(sql: impl Into<String>) -> Self {
        Peticion {
            sql: sql.into(),
            dividir: true,
            parametros: Vec::new(),
            tamano_lote: 500,
            max_bytes_celda: 256 * 1024,
            al_fallar: AlFallar::Detener,
            tiempo_limite: None,
            confirmada: false,
            origen: OrigenPeticion::Editor,
            base: None,
        }
    }
}

/// Cancelación compartida entre la interfaz y el controlador.
#[derive(Debug, Clone, Default)]
pub struct Cancelacion(CancellationToken);

impl Cancelacion {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancelar(&self) {
        self.0.cancel();
    }
    pub fn cancelada(&self) -> bool {
        self.0.is_cancelled()
    }
    /// Termina cuando se cancela (para `tokio::select!`).
    pub async fn esperar(&self) {
        self.0.cancelled().await
    }
}

#[derive(Debug)]
struct EstadoCupo {
    /// `None` = sin límite.
    restante: Option<u64>,
    cerrado: bool,
}

/// Cupo de filas que el controlador puede leer antes de esperar.
#[derive(Debug, Clone)]
pub struct Cupo {
    estado: Arc<Mutex<EstadoCupo>>,
    aviso: Arc<Notify>,
}

impl Cupo {
    /// Sin límite: se lee todo.
    pub fn ilimitado() -> Self {
        Cupo { estado: Arc::new(Mutex::new(EstadoCupo { restante: None, cerrado: false })), aviso: Arc::new(Notify::new()) }
    }

    /// Empieza con `n` filas.
    pub fn con(n: u64) -> Self {
        Cupo { estado: Arc::new(Mutex::new(EstadoCupo { restante: Some(n), cerrado: false })), aviso: Arc::new(Notify::new()) }
    }

    /// Añade `n` filas más (`None` = quitar el límite).
    pub fn ampliar(&self, n: Option<u64>) {
        {
            let mut e = self.estado.lock().unwrap_or_else(|e| e.into_inner());
            e.restante = match (e.restante, n) {
                (Some(a), Some(b)) => Some(a.saturating_add(b)),
                _ => None,
            };
        }
        self.aviso.notify_waiters();
    }

    /// No se quieren más filas: el controlador cierra el cursor.
    pub fn cerrar(&self) {
        self.estado.lock().unwrap_or_else(|e| e.into_inner()).cerrado = true;
        self.aviso.notify_waiters();
    }

    /// Toma hasta `n` filas del cupo; espera si está agotado. Devuelve 0 si
    /// se cerró.
    pub async fn tomar(&self, n: u64) -> u64 {
        loop {
            let espera = self.aviso.notified();
            {
                let mut e = self.estado.lock().unwrap_or_else(|e| e.into_inner());
                if e.cerrado {
                    return 0;
                }
                match e.restante {
                    None => return n,
                    Some(r) if r > 0 => {
                        let t = r.min(n);
                        e.restante = Some(r - t);
                        return t;
                    }
                    Some(_) => {}
                }
            }
            espera.await;
        }
    }

    /// ¿Está esperando a que la interfaz pida más?
    pub fn agotado(&self) -> bool {
        let e = self.estado.lock().unwrap_or_else(|e| e.into_inner());
        !e.cerrado && e.restante == Some(0)
    }
}

/// Control de una ejecución.
#[derive(Debug, Clone)]
pub struct Control {
    pub cancelacion: Cancelacion,
    pub cupo: Cupo,
}

impl Control {
    pub fn new(cupo: Cupo) -> Self {
        Control { cancelacion: Cancelacion::new(), cupo }
    }
}

/// Nivel de un mensaje del servidor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NivelMensaje {
    Informacion,
    Aviso,
    Error,
}

/// Evento de una ejecución, en orden.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EventoEjecucion {
    /// Empieza la sentencia `indice` del script.
    Sentencia { indice: usize, sql: String, rango: Rango, posicion: Posicion },
    /// Nuevo conjunto de resultados (numerado en toda la ejecución).
    Columnas { conjunto: usize, sentencia: usize, columnas: Arc<[Columna]> },
    Filas { conjunto: usize, filas: Vec<Fila> },
    /// Fin de un conjunto. `completo` es falso si se cerró el cupo o se
    /// canceló antes de leerlo entero.
    FinConjunto { conjunto: usize, filas: u64, completo: bool },
    /// El cupo se agotó: el cursor sigue abierto esperando.
    EsperandoCupo { conjunto: usize },
    /// `RAISE NOTICE`, `PRINT`, `SHOW WARNINGS`…
    Mensaje { sentencia: usize, nivel: NivelMensaje, texto: String },
    /// Fin de una sentencia (con éxito o error).
    FinSentencia(ResumenSentencia),
}

/// Resumen de una sentencia.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResumenSentencia {
    pub indice: usize,
    pub clase: ClaseSentencia,
    /// Filas afectadas (INSERT, UPDATE, DELETE…).
    pub afectadas: Option<u64>,
    /// Filas devueltas en total por sus conjuntos.
    pub devueltas: u64,
    /// Tiempo hasta la primera fila (o hasta el final si no devuelve).
    pub hasta_primera_fila: Duration,
    pub duracion: Duration,
    /// Mensaje del error (traducible con `dbcontroler_sql::errores`).
    pub error: Option<dbcontroler_sql::errores::ErrorServidor>,
}

/// Resumen de la ejecución entera.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResumenEjecucion {
    pub sentencias: Vec<ResumenSentencia>,
    pub duracion: Duration,
    pub cancelada: bool,
    /// Queda una transacción abierta (la barra lo muestra).
    pub transaccion_abierta: bool,
    /// Base en la que ha quedado la sesión al terminar (cambia con un
    /// `USE` del script); con el criterio de [`Peticion::base`]. La
    /// pone la fachada.
    #[serde(default)]
    pub base: Option<String>,
}

/// Canal por el que el controlador entrega los eventos.
pub type Salida = async_channel::Sender<EventoEjecucion>;

/// Nivel de aislamiento de una transacción.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Aislamiento {
    LecturaNoConfirmada,
    LecturaConfirmada,
    LecturaRepetible,
    Serializable,
    /// SQL Server.
    Instantanea,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_cupo_reparte_y_espera() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let c = Cupo::con(5);
            assert_eq!(c.tomar(3).await, 3);
            assert_eq!(c.tomar(3).await, 2);
            assert!(c.agotado());
            let c2 = c.clone();
            let espera = tokio::spawn(async move { c2.tomar(10).await });
            tokio::task::yield_now().await;
            c.ampliar(Some(4));
            assert_eq!(espera.await.unwrap(), 4);
            c.cerrar();
            assert_eq!(c.tomar(1).await, 0);
            assert_eq!(Cupo::ilimitado().tomar(7).await, 7);
        });
    }
}
