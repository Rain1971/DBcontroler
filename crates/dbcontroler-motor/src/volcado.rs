//! Volcado y restauración básicos en SQL.
//!
//! El volcado es un script del dialecto de origen: DDL de los objetos
//! elegidos (en orden de dependencias por claves foráneas), datos como
//! INSERT multi-fila y, al final, las claves foráneas e índices. No
//! sustituye a `pg_dump` o `mysqldump` (permisos, roles, propiedades del
//! servidor): la interfaz lo dice y, si encuentra esas herramientas en el
//! `PATH`, ofrece usarlas.
//!
//! Restaurar ejecuta un script con [`dbcontroler_sql::lexico::dividir_sentencias`]
//! sentencia a sentencia, con progreso por bytes.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::introspeccion::RefObjeto;

/// Opciones del volcado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpcionesVolcado {
    /// Objetos (vacío = todos los del ámbito).
    pub objetos: Vec<RefObjeto>,
    pub estructura: bool,
    pub datos: bool,
    /// `DROP … IF EXISTS` antes de cada CREATE.
    pub borrar_antes: bool,
    pub filas_por_insert: usize,
    /// Envolver en una transacción.
    pub transaccion: bool,
    pub destino: PathBuf,
    /// Base que se vuelca cuando `objetos` está vacío (con el criterio de
    /// [`crate::ejecucion::Peticion::base`]). `None` = la de la conexión.
    #[serde(default)]
    pub base: Option<String>,
}

/// Opciones de la restauración.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpcionesRestauracion {
    pub origen: PathBuf,
    /// Seguir si una sentencia falla.
    pub continuar_si_falla: bool,
    /// Todo en una transacción (donde el DDL es transaccional).
    pub transaccion: bool,
    /// Base en la que se restaura (el volcado no lleva la base). `None` = la
    /// de la conexión.
    #[serde(default)]
    pub base: Option<String>,
}

/// Informe de un volcado o una restauración.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InformeVolcado {
    pub objetos: u64,
    pub filas: u64,
    pub bytes: u64,
    pub sentencias: u64,
    /// (número de sentencia, error)
    pub errores: Vec<(u64, String)>,
}
