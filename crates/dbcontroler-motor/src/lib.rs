//! dbcontroler-motor: conexiones y motores de DBcontroler.
//!
//! Capas, de abajo arriba (ver docs/DISENO.md, «dbcontroler-motor»):
//!
//! * Tipos comunes: [`valor`] (valores y columnas unificados), [`error`].
//! * Configuración: [`rutas`], [`perfil`] (`conexiones.toml`),
//!   [`secretos`] (llavero del sistema), [`dbeaver`] (importar conexiones).
//! * Controladores: el trait [`controlador::Controlador`] (abre sesiones) y
//!   [`controlador::Sesion`] (una conexión viva), con sus implementaciones
//!   en [`motores`]: sqlx para MySQL, MariaDB, PostgreSQL y SQLite;
//!   tiberius para SQL Server. Transporte: [`ssh`] (túnel) y [`tls`] (fallos de
//!   negociación y reserva sin cifrar del modo «preferido»).
//! * Lo que se pide a una sesión: [`ejecucion`] (por lotes, con cupo y
//!   cancelación), [`introspeccion`], [`plan`] (EXPLAIN normalizado) y
//!   [`edicion`] (INSERT, UPDATE y DELETE seguros por clave).
//! * Datos en memoria para la cuadrícula: [`resultado`].
//! * Archivos: [`transferencia`] (CSV, JSON, Excel, INSERT) y [`volcado`].
//! * Memoria del usuario: [`historial`] (consultas y scripts guardados).
//! * [`fachada`]: el [`fachada::Servicio`] que usa la interfaz. Tiene su
//!   propio runtime de tokio; la interfaz, síncrona en el hilo de GTK,
//!   recibe los resultados por canales (`Pendiente<T>` es un `Future` que
//!   se espera con `glib::spawn_future_local`).

pub mod controlador;
pub mod dbeaver;
pub mod edicion;
pub mod ejecucion;
pub mod error;
pub mod fachada;
pub mod historial;
pub mod introspeccion;
pub mod motores;
pub mod perfil;
pub mod plan;
pub mod resultado;
pub mod rutas;
pub mod secretos;
pub mod sentencias;
pub mod ssh;
pub mod tls;
mod trabajos;
pub mod transferencia;
pub mod valor;
pub mod volcado;

pub use dbcontroler_sql as sql;
pub use dbcontroler_sql::Dialecto;
pub use error::{Error, Result};
pub use valor::{Columna, Fila, Motor, TipoLogico, Valor};

/// Versión del paquete.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Preparación global que hay que hacer una vez por proceso antes de abrir
/// conexiones: instala `ring` como proveedor criptográfico de rustls (sqlx
/// y tiberius comparten rustls y, si hay dos proveedores compilados, rustls
/// no elige solo). Se puede llamar varias veces.
pub fn iniciar() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
