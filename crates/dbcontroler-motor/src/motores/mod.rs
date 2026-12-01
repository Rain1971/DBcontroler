//! Implementaciones de los controladores.
//!
//! * [`mysql`]: MySQL y MariaDB (sqlx, protocolo MySQL). La variante se
//!   detecta por la versión (`…-MariaDB`) y cambia el dialecto.
//! * [`postgres`]: PostgreSQL (sqlx).
//! * [`sqlite`]: SQLite (sqlx con la biblioteca incluida).
//! * [`sqlserver`]: SQL Server (tiberius, TDS 7.3+, TLS con rustls).
//!
//! Las consultas de introspección de cada motor viven en su módulo como
//! constantes `const SQL_…: &str` con un comentario de la versión mínima
//! del servidor.

pub(crate) mod comun;
pub mod mysql;
pub mod postgres;
pub mod sqlite;
pub mod sqlserver;

use std::sync::Arc;

use crate::controlador::Controlador;
use crate::valor::Motor;

/// Controlador de un motor.
pub fn controlador(motor: Motor) -> Arc<dyn Controlador> {
    match motor {
        Motor::MySql | Motor::MariaDb => Arc::new(mysql::ControladorMySql { motor }),
        Motor::Postgres => Arc::new(postgres::ControladorPostgres),
        Motor::Sqlite => Arc::new(sqlite::ControladorSqlite),
        Motor::SqlServer => Arc::new(sqlserver::ControladorSqlServer),
    }
}
