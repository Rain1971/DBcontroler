//! Errores del motor.

use dbcontroler_sql::errores::{ErrorServidor, ErrorTraducido};
use dbcontroler_sql::{Catalogo, Dialecto};

/// Error del motor. Los mensajes van en español; los del servidor se
/// conservan tal cual en [`Error::Servidor`] y se explican con
/// [`Error::traducir`].
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No se llega al servidor: conexión rechazada, nombre que no se
    /// resuelve, red inalcanzable o sin respuesta a tiempo al conectar.
    #[error("no se llega al servidor: {0}")]
    Inalcanzable(String),
    /// Se llegó al servidor, pero la conexión se cortó o el protocolo
    /// falló (al conectar o durante la sesión).
    #[error("falló la conexión: {0}")]
    Conexion(String),
    /// Usuario o contraseña incorrectos, o método de autenticación no
    /// admitido.
    #[error("autenticación rechazada: {0}")]
    Autenticacion(String),
    /// Error devuelto por el servidor al ejecutar algo.
    #[error("{}", .0.mensaje)]
    Servidor(ErrorServidor),
    /// Cancelado por el usuario.
    #[error("cancelado")]
    Cancelado,
    /// Se agotó el tiempo de espera.
    #[error("se agotó el tiempo de espera ({0} s)")]
    TiempoAgotado(u64),
    /// La conexión es de solo lectura y la sentencia modifica datos o
    /// estructura.
    #[error("la conexión «{0}» es de solo lectura")]
    SoloLectura(String),
    /// Hace falta la confirmación explícita del usuario (producción,
    /// consulta peligrosa). La interfaz pregunta y repite con
    /// `Peticion::confirmada = true`.
    #[error("hace falta confirmación: {0}")]
    RequiereConfirmacion(String),
    /// La tabla no tiene clave primaria ni única no nula: no se puede editar
    /// por filas de forma segura.
    #[error("la tabla {0} no tiene clave primaria ni única: no se puede editar fila a fila")]
    SinClave(String),
    /// Al aplicar cambios, una sentencia afectó a un número de filas
    /// distinto del esperado (la fila cambió o desapareció). Se deshace todo.
    #[error("la fila ha cambiado o ya no existe (afectadas {afectadas}, se esperaba {esperadas}); no se ha guardado nada")]
    FilaCambiada { esperadas: u64, afectadas: u64 },
    /// El motor no admite la operación.
    #[error("no disponible en {motor}: {operacion}")]
    NoSoportado { motor: String, operacion: String },
    /// Túnel SSH.
    #[error("túnel SSH: {0}")]
    Ssh(String),
    /// TLS: certificado que no se pudo verificar, archivos de certificado,
    /// servidor sin TLS cuando se exige.
    #[error("TLS: {0}")]
    Tls(String),
    /// El servidor respondió, pero no se pudo acordar la versión o el
    /// cifrado TLS (solo ofrece TLS 1.0 o 1.1 o cifrados obsoletos). Ver
    /// [`crate::tls`].
    #[error("el servidor ha respondido, pero no se ha podido acordar el cifrado TLS: {detalle}")]
    NegociacionTls {
        /// Texto del error de rustls.
        detalle: String,
        /// El protocolo cifra siempre el inicio de sesión (SQL Server), así
        /// que ir «sin cifrar» no lo evita.
        inicio_siempre_cifrado: bool,
    },
    /// Llavero del sistema (Secret Service).
    #[error("llavero: {0}")]
    Llavero(String),
    /// Archivos de configuración (`conexiones.toml`…).
    #[error("configuración: {0}")]
    Configuracion(String),
    /// Formatos de importación y exportación.
    #[error("formato: {0}")]
    Formato(String),
    /// La sesión no existe o ya se cerró.
    #[error("la sesión ya no está abierta")]
    SesionCerrada,
    /// Del asistente SQL (dividir, analizar, generar DDL).
    #[error(transparent)]
    Sql(#[from] dbcontroler_sql::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Error inesperado de una biblioteca.
    #[error("{0}")]
    Interno(String),
}

impl Error {
    /// Explicación en español para mostrar al usuario si es un error del
    /// servidor.
    pub fn traducir(&self, dialecto: Dialecto, catalogo: Option<&Catalogo>) -> Option<ErrorTraducido> {
        match self {
            Error::Servidor(e) => Some(dbcontroler_sql::errores::traducir(dialecto, e, catalogo)),
            _ => None,
        }
    }

    /// ¿Merece la pena reintentar sin cambiar nada?
    pub fn reintentable(&self) -> bool {
        matches!(self, Error::Conexion(_) | Error::Inalcanzable(_) | Error::TiempoAgotado(_))
    }

    /// Explicación para el usuario de los errores de transporte que lo
    /// necesitan (hoy, el fallo de negociación TLS).
    pub fn explicacion(&self) -> Option<String> {
        match self {
            Error::NegociacionTls { detalle, inicio_siempre_cifrado } => Some(crate::tls::explicar_negociacion(*inicio_siempre_cifrado, detalle)),
            _ => None,
        }
    }

    /// ¿Es un fallo del transporte (la sesión ya no sirve o no se abrió)?
    pub fn es_de_conexion(&self) -> bool {
        matches!(self, Error::Conexion(_) | Error::Inalcanzable(_))
    }
}

/// Resultado del motor.
pub type Result<T> = std::result::Result<T, Error>;
