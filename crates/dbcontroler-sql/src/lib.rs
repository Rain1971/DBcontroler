//! dbcontroler-sql: asistente de consultas de DBcontroler.
//!
//! Todo lo que ayuda a escribir SQL sin tocar la red ni la interfaz:
//!
//! * [`dialecto`]: los cinco dialectos (MySQL, MariaDB, PostgreSQL, SQLite y
//!   SQL Server), cómo se citan los identificadores y qué palabras clave y
//!   funciones tiene cada uno.
//! * [`catalogo`]: la foto del esquema real (tablas, columnas, claves) que
//!   usan el autocompletado, la validación y el constructor visual. La
//!   rellena `dbcontroler-motor` a partir de la introspección.
//! * [`lexico`]: tokenizador con posiciones y división de scripts en
//!   sentencias (`;`, `DELIMITER` de MySQL, `GO` de SQL Server).
//! * [`completado`]: autocompletado según el contexto del cursor.
//! * [`formato`]: formateador.
//! * [`validacion`]: avisos en español (UPDATE sin WHERE, producto
//!   cartesiano, columnas inexistentes…).
//! * [`explicacion`]: qué hace una consulta, contado en español.
//! * [`errores`]: errores del servidor traducidos a mensajes comprensibles.
//! * [`constructor`]: modelo del constructor visual de consultas, SQL ⇄
//!   modelo.
//! * [`asistente`]: asistente guiado («quiero ver / contar / sumar … de …
//!   donde …») y su intérprete de frases.
//! * [`plantillas`]: fragmentos reutilizables con marcadores.
//! * [`ddl`]: CREATE y ALTER por dialecto para el diseñador de tablas.
//! * [`usuarios`]: usuarios, roles y permisos: lectura y SQL de los cambios.
//!
//! Todo es determinista y síncrono: se puede llamar desde el hilo de la
//! interfaz siempre que la entrada sea de tamaño razonable (un editor); los
//! scripts grandes se analizan en un hilo aparte.

mod analisis;
pub mod asistente;
pub mod catalogo;
pub mod completado;
pub mod constructor;
pub mod ddl;
pub mod dialecto;
pub mod errores;
pub mod explicacion;
pub mod formato;
pub mod lexico;
pub mod plantillas;
pub mod usuarios;
pub mod validacion;

pub use catalogo::{Catalogo, ColumnaCat, ForaneaCat, RefTabla, TablaCat, TipoTablaCat};
pub use dialecto::Dialecto;

/// Versión del paquete.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Rango de bytes dentro del texto analizado (siempre en límites de
/// carácter UTF-8). Es lo que usa el editor para subrayar o reemplazar.
pub type Rango = std::ops::Range<usize>;

/// Posición legible para el usuario: línea y columna empiezan en 1 y la
/// columna cuenta caracteres, no bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct Posicion {
    pub linea: u32,
    pub columna: u32,
}

/// Errores del asistente.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// El texto no se puede analizar. El mensaje ya está en español.
    #[error("error de sintaxis en la línea {}, columna {}: {mensaje}", posicion.linea, posicion.columna)]
    Sintaxis { mensaje: String, posicion: Posicion, rango: Option<Rango> },
    /// La consulta es válida pero no cabe en el modelo del constructor
    /// visual (subconsultas, UNION, funciones de ventana…).
    #[error("la consulta no se puede representar en el constructor visual: {0}")]
    NoRepresentable(String),
    /// La frase del asistente guiado no se entiende.
    #[error("no entiendo la petición: {0}")]
    FraseNoEntendida(String),
    /// La operación no existe en este dialecto (por ejemplo, cambiar el tipo
    /// de una columna en SQLite sin reconstruir la tabla).
    #[error("{operacion} no está disponible en {dialecto}")]
    NoSoportado { operacion: String, dialecto: Dialecto },
    /// Datos de entrada incoherentes (por ejemplo, una tabla sin columnas).
    #[error("{0}")]
    Invalido(String),
}

/// Resultado de este paquete.
pub type Result<T> = std::result::Result<T, Error>;
