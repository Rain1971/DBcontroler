//! SQLite con sqlx (biblioteca incluida en el ejecutable).
//!
//! * Conexión: `SqliteConnectOptions::filename`, `create_if_missing` solo
//!   si el perfil lleva la opción `crear = "si"` (la pone el formulario
//!   «Nueva base SQLite»), `read_only` y `PRAGMA query_only` si el perfil
//!   es de solo lectura, `foreign_keys(true)` y `busy_timeout` de 5 s.
//! * Bases adjuntas (`ATTACH`) = esquemas (`main`, `temp`, …).
//! * Tipos dinámicos: el tipo lógico sale del tipo declarado de la columna
//!   y, si no lo hay (expresiones), del valor de la primera fila. Cada
//!   celda se lee según su tipo real (entero, real, texto o binario).
//! * Cancelar: `sqlite3_interrupt` sobre el manejador, que se guarda al
//!   conectar (la función se puede llamar desde cualquier hilo).
//! * Introspección: `sqlite_schema` y las funciones de tabla
//!   `pragma_table_xinfo`, `pragma_foreign_key_list`, `pragma_index_list`
//!   y `pragma_index_xinfo` (unidas en una consulta por esquema); filas
//!   aproximadas de `sqlite_stat1` y tamaños de `dbstat` si existen. El
//!   DDL es el texto guardado en `sqlite_schema.sql`.
//! * Plan: `EXPLAIN QUERY PLAN`. Con «analizar» se ejecuta la consulta y se
//!   mide el tiempo (dentro de un SAVEPOINT que se deshace si modifica).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use dbcontroler_sql::validacion::ClaseSentencia;
use dbcontroler_sql::{Catalogo, ColumnaCat, Dialecto, ForaneaCat, RefTabla, TablaCat, TipoTablaCat};
use futures::TryStreamExt;
use sqlx::sqlite::{SqliteArguments, SqliteConnectOptions, SqliteRow};
use sqlx::{Column, ConnectOptions, Connection, Executor, Row, Sqlite, TypeInfo, ValueRef};

use super::comun::{self, Basica, Ejecutor, Fin, FilaTexto};
use crate::controlador::{CanceladorServidor, Controlador, DestinoConexion, Sesion};
use crate::edicion::{ColumnaValor, LoteCambios, ResultadoCambios};
use crate::ejecucion::{Aislamiento, Control, Peticion, ResumenEjecucion, Salida};
use crate::introspeccion::{
    Ambito, BaseDatos, ClaveForanea, ClavePrimaria, ColumnaIndice, ColumnaTabla, DetalleRutina, DetalleSecuencia,
    DetalleTabla, Disparador, Esquema, Indice, InfoServidor, ObjetoResumen, RefObjeto, Restriccion, TipoObjeto,
    TipoRestriccion,
};
use crate::plan::Plan;
use crate::valor::{Columna, Fila, Motor, TipoLogico, Valor};
use crate::{Error, Result};

/// Controlador de SQLite.
#[derive(Debug, Clone, Copy)]
pub struct ControladorSqlite;

/// Sesión SQLite.
pub struct SesionSqlite {
    pub(crate) conexion: sqlx::SqliteConnection,
    pub(crate) info: Option<InfoServidor>,
    pub(crate) en_transaccion: bool,
    pub(crate) autocommit: bool,
    pub(crate) solo_lectura: bool,
    pub(crate) archivo: PathBuf,
    pub(crate) cancelador: Arc<CanceladorSqlite>,
}

/// Interrumpe la sentencia en curso con `sqlite3_interrupt`.
#[derive(Debug, Default)]
pub struct CanceladorSqlite {
    /// Manejador `sqlite3*` mientras la conexión está abierta.
    manejador: Mutex<Option<usize>>,
}

#[async_trait]
impl CanceladorServidor for CanceladorSqlite {
    async fn cancelar(&self) -> Result<()> {
        let m = self.manejador.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = *m {
            // SAFETY: el puntero es de una conexión abierta (se quita antes
            // de cerrarla, con este mismo cerrojo) y `sqlite3_interrupt` se
            // puede llamar desde cualquier hilo.
            unsafe { libsqlite3_sys::sqlite3_interrupt(p as *mut libsqlite3_sys::sqlite3) };
        }
        Ok(())
    }
}

#[async_trait]
impl Controlador for ControladorSqlite {
    fn motor(&self) -> Motor {
        Motor::Sqlite
    }

    async fn conectar(&self, destino: &DestinoConexion) -> Result<Box<dyn Sesion>> {
        let perfil = &destino.perfil;
        let archivo = perfil
            .archivo
            .clone()
            .ok_or_else(|| Error::Configuracion("el perfil de SQLite no indica el archivo".into()))?;
        let crear = perfil.opciones.get("crear").is_some_and(|v| matches!(v.as_str(), "si" | "sí" | "true" | "1"));
        let memoria = archivo.as_os_str() == ":memory:";
        if !crear && !memoria && !archivo.exists() {
            return Err(Error::Conexion(format!("no existe el archivo {}", archivo.display())));
        }
        let opciones = if memoria {
            SqliteConnectOptions::new().in_memory(true)
        } else {
            SqliteConnectOptions::new().filename(&archivo).create_if_missing(crear)
        }
        .read_only(perfil.solo_lectura)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5))
        .disable_statement_logging();
        // Un archivo no es un servidor: si tarda (bloqueado), es tiempo
        // agotado y no «no se llega al servidor».
        let mut conexion = comun::con_espera(perfil.espera_conexion_s, async { opciones.connect().await.map_err(comun::error_sqlx) })
            .await
            .map_err(|e| match e {
                Error::Inalcanzable(_) => Error::TiempoAgotado(u64::from(perfil.espera_conexion_s.max(1))),
                otro => otro,
            })?;
        if perfil.solo_lectura {
            conexion.execute("PRAGMA query_only = ON").await.map_err(comun::error_sqlx)?;
        }
        let manejador = conexion.lock_handle().await.map_err(comun::error_sqlx)?.as_raw_handle().as_ptr() as usize;
        let cancelador = Arc::new(CanceladorSqlite { manejador: Mutex::new(Some(manejador)) });
        let mut s = SesionSqlite {
            conexion,
            info: None,
            en_transaccion: false,
            autocommit: perfil.autocommit,
            solo_lectura: perfil.solo_lectura,
            archivo,
            cancelador,
        };
        s.info().await?;
        Ok(Box::new(s))
    }
}

impl SesionSqlite {
    /// Esquema de un ámbito u objeto (`main` por defecto).
    fn esquema_de(esquema: Option<&str>) -> String {
        esquema.filter(|e| !e.is_empty()).unwrap_or("main").to_string()
    }

    fn lit(t: &str) -> String {
        Dialecto::Sqlite.literal_texto(t)
    }

    fn id(t: &str) -> String {
        Dialecto::Sqlite.citar(t)
    }

    async fn nombres_esquemas(&mut self) -> Result<Vec<String>> {
        Ok(self.textos("SELECT name FROM pragma_database_list ORDER BY seq").await?.iter().map(|f| f.s(0)).collect())
    }

    /// Filas aproximadas por tabla (`sqlite_stat1`, si existe).
    async fn filas_aprox(&mut self, esquema: &str) -> std::collections::HashMap<String, u64> {
        let e = Self::id(esquema);
        let existe = self
            .textos(&format!("SELECT 1 FROM {e}.sqlite_schema WHERE name = 'sqlite_stat1'"))
            .await
            .map(|v| !v.is_empty())
            .unwrap_or(false);
        if !existe {
            return Default::default();
        }
        self.textos(&format!("SELECT tbl, max(CAST(stat AS INTEGER)) FROM {e}.sqlite_stat1 GROUP BY tbl"))
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|f| Some((f.s(0), f.u(1)?)))
            .collect()
    }

    /// Bytes por tabla (datos + índices) con `dbstat`, si está compilado.
    async fn tamanos(&mut self, esquema: &str) -> std::collections::HashMap<String, u64> {
        let sql = format!(
            "SELECT m.tbl_name, sum(d.pgsize) FROM dbstat({}) d JOIN {}.sqlite_schema m ON m.name = d.name GROUP BY m.tbl_name",
            Self::lit(esquema),
            Self::id(esquema)
        );
        self.textos(&sql).await.unwrap_or_default().into_iter().filter_map(|f| Some((f.s(0), f.u(1)?))).collect()
    }

    async fn clave_primaria_de(&mut self, esquema: &str, tabla: &str) -> Result<Vec<String>> {
        let sql = format!(
            "SELECT name FROM pragma_table_info({}, {}) WHERE pk > 0 ORDER BY pk",
            Self::lit(tabla),
            Self::lit(esquema)
        );
        Ok(self.textos(&sql).await?.iter().map(|f| f.s(0)).collect())
    }

    /// Lee las claves foráneas que salen de las tablas (`hacia` = solo las
    /// que apuntan a esa tabla) agrupadas por (tabla, id).
    async fn foraneas(&mut self, esquema: &str, de: Option<&str>, hacia: Option<&str>) -> Result<Vec<ClaveForanea>> {
        let e = Self::id(esquema);
        let mut filtro = String::new();
        if let Some(t) = de {
            filtro.push_str(&format!(" AND m.name = {}", Self::lit(t)));
        }
        if let Some(t) = hacia {
            filtro.push_str(&format!(" AND f.\"table\" = {} COLLATE NOCASE", Self::lit(t)));
        }
        let sql = format!(
            "SELECT m.name, f.id, f.\"table\", f.\"from\", f.\"to\", f.on_delete, f.on_update \
             FROM {e}.sqlite_schema m JOIN pragma_foreign_key_list(m.name, {}) f \
             WHERE m.type = 'table'{filtro} ORDER BY m.name, f.id, f.seq",
            Self::lit(esquema)
        );
        let filas = self.textos(&sql).await?;
        let mut r: Vec<(String, i64, ClaveForanea)> = Vec::new();
        for f in filas {
            let (tabla, id) = (f.s(0), f.n(1).unwrap_or(0));
            let nueva = !matches!(r.last(), Some((t, i, _)) if *t == tabla && *i == id);
            if nueva {
                let objeto = |n: String| RefObjeto { base: None, esquema: Some(esquema.to_string()), nombre: n, tipo: TipoObjeto::Tabla };
                r.push((
                    tabla.clone(),
                    id,
                    ClaveForanea {
                        nombre: None,
                        tabla: objeto(tabla.clone()),
                        columnas: vec![],
                        destino: objeto(f.s(2)),
                        columnas_destino: vec![],
                        al_borrar: f.nv(5).filter(|a| a != "NO ACTION"),
                        al_actualizar: f.nv(6).filter(|a| a != "NO ACTION"),
                    },
                ));
            }
            let fk = &mut r.last_mut().expect("recién añadida").2;
            fk.columnas.push(f.s(3));
            if let Some(to) = f.o(4) {
                fk.columnas_destino.push(to);
            }
        }
        let mut salida = Vec::with_capacity(r.len());
        for (_, _, mut fk) in r {
            // Sin columnas destino, la clave apunta a la clave primaria.
            if fk.columnas_destino.is_empty() {
                fk.columnas_destino = self.clave_primaria_de(esquema, &fk.destino.nombre).await.unwrap_or_default();
            }
            salida.push(fk);
        }
        Ok(salida)
    }

    async fn sql_de(&mut self, esquema: &str, nombre: &str) -> Result<Option<(String, Option<String>, String)>> {
        let sql = format!(
            "SELECT type, sql, tbl_name FROM {}.sqlite_schema WHERE name = {}",
            Self::id(esquema),
            Self::lit(nombre)
        );
        Ok(self.textos(&sql).await?.into_iter().next().map(|f| (f.s(0), f.o(1), f.s(2))))
    }

    async fn texto_unico(&mut self, sql: &str) -> Result<Option<String>> {
        Ok(self.textos(sql).await?.into_iter().next().and_then(|f| f.o(0)))
    }

    /// Tipos declarados de las columnas que devuelve `sql` (preparándola
    /// sin ejecutarla). `None` si no es una sola sentencia o no se puede.
    async fn tipos_declarados(&mut self, sql: &str) -> Option<Vec<Option<String>>> {
        use libsqlite3_sys as ffi;
        use std::ffi::{CStr, CString};
        let texto = CString::new(sql).ok()?;
        let mut h = self.conexion.lock_handle().await.ok()?;
        let db = h.as_raw_handle().as_ptr();
        let mut stmt: *mut ffi::sqlite3_stmt = std::ptr::null_mut();
        let mut resto: *const std::ffi::c_char = std::ptr::null();
        // SAFETY: `db` es válido mientras dure el cerrojo; la sentencia se
        // prepara y se libera aquí mismo sin ejecutarse.
        unsafe {
            let rc = ffi::sqlite3_prepare_v2(db, texto.as_ptr(), -1, &mut stmt, &mut resto);
            if rc != ffi::SQLITE_OK || stmt.is_null() {
                return None;
            }
            let sobra = if resto.is_null() { "" } else { CStr::from_ptr(resto).to_str().unwrap_or("") };
            let r = if sobra.trim().trim_matches(';').trim().is_empty() {
                let n = ffi::sqlite3_column_count(stmt);
                Some(
                    (0..n)
                        .map(|i| {
                            let p = ffi::sqlite3_column_decltype(stmt, i);
                            (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
                        })
                        .collect(),
                )
            } else {
                None
            };
            ffi::sqlite3_finalize(stmt);
            r
        }
    }

    /// ¿Está SQLite en modo de confirmación automática (sin transacción)?
    async fn autocommit_sqlite(&mut self) -> Result<bool> {
        let mut h = self.conexion.lock_handle().await.map_err(comun::error_sqlx)?;
        // SAFETY: el manejador es válido mientras dure el cerrojo.
        let a = unsafe { libsqlite3_sys::sqlite3_get_autocommit(h.as_raw_handle().as_ptr()) };
        Ok(a != 0)
    }
}

/// Tipo lógico a partir del tipo de sqlx (declarado o del valor).
fn tipo_logico(nombre: &str) -> TipoLogico {
    match nombre.to_ascii_uppercase().as_str() {
        "BOOLEAN" | "BOOL" => TipoLogico::Booleano,
        "INTEGER" | "INT4" | "INT8" | "BIGINT" | "INT" => TipoLogico::Entero,
        "REAL" | "FLOAT" | "DOUBLE" => TipoLogico::Real,
        "NUMERIC" => TipoLogico::Decimal,
        "TEXT" => TipoLogico::Texto,
        "BLOB" => TipoLogico::Binario,
        "DATE" => TipoLogico::Fecha,
        "TIME" => TipoLogico::Hora,
        "DATETIME" => TipoLogico::FechaHora,
        _ => TipoLogico::Otro,
    }
}

/// Tipo lógico a partir del tipo declarado en `CREATE TABLE` (reglas de
/// afinidad de SQLite más los nombres habituales).
pub fn tipo_logico_declarado(declarado: &str) -> TipoLogico {
    let d = declarado.to_ascii_uppercase();
    let base = d.split('(').next().unwrap_or("").trim();
    if base.is_empty() {
        return TipoLogico::Otro;
    }
    match base {
        "BOOLEAN" | "BOOL" => TipoLogico::Booleano,
        "DATE" => TipoLogico::Fecha,
        "TIME" => TipoLogico::Hora,
        "DATETIME" | "TIMESTAMP" => TipoLogico::FechaHora,
        "TIMESTAMPTZ" | "DATETIMEOFFSET" => TipoLogico::FechaHoraZona,
        "JSON" | "JSONB" => TipoLogico::Json,
        "UUID" | "GUID" => TipoLogico::Uuid,
        "DECIMAL" | "NUMERIC" | "MONEY" => TipoLogico::Decimal,
        _ if base.contains("INT") => TipoLogico::Entero,
        _ if base.contains("CHAR") || base.contains("CLOB") || base.contains("TEXT") => TipoLogico::Texto,
        _ if base.contains("BLOB") || base.contains("BINARY") => TipoLogico::Binario,
        _ if base.contains("REAL") || base.contains("FLOA") || base.contains("DOUB") => TipoLogico::Real,
        _ => TipoLogico::Decimal,
    }
}

fn columnas(fila: &SqliteRow) -> Vec<Columna> {
    columnas_con(fila, None)
}

/// Columnas de un conjunto. `declarados`: tipos de `CREATE TABLE` leídos
/// al preparar la sentencia (sqlx solo da la afinidad).
fn columnas_con(fila: &SqliteRow, declarados: Option<&[Option<String>]>) -> Vec<Columna> {
    let declarados = declarados.filter(|d| d.len() == fila.len());
    fila.columns()
        .iter()
        .map(|c| {
            if let Some(decl) = declarados.and_then(|d| d[c.ordinal()].as_deref()) {
                let tipo = tipo_logico_declarado(decl);
                if tipo != TipoLogico::Otro {
                    let (longitud, precision, escala) = medidas(decl);
                    let mut col = Columna::simple(c.name(), decl, tipo);
                    col.longitud = longitud;
                    col.precision = precision;
                    col.escala = escala;
                    return col;
                }
            }
            let ti = c.type_info();
            let nombre = ti.name().to_string();
            let mut tipo = tipo_logico(&nombre);
            if tipo == TipoLogico::Otro || ti.is_null() {
                // Expresión: el tipo del valor de la primera fila.
                tipo = fila
                    .try_get_raw(c.ordinal())
                    .ok()
                    .filter(|v| !v.is_null())
                    .map(|v| tipo_logico(v.type_info().name()))
                    .unwrap_or(TipoLogico::Otro);
            }
            Columna::simple(c.name(), &nombre, tipo)
        })
        .collect()
}

fn fila(r: &SqliteRow, cols: &[Columna], max: usize) -> Fila {
    (0..r.len()).map(|i| valor(r, i, cols.get(i).map(|c| c.tipo).unwrap_or(TipoLogico::Otro), max)).collect()
}

/// Valor de una celda según su tipo real y el lógico de la columna.
fn valor(r: &SqliteRow, i: usize, tipo: TipoLogico, max: usize) -> Valor {
    let Ok(v) = r.try_get_raw(i) else { return Valor::Nulo };
    if v.is_null() {
        return Valor::Nulo;
    }
    let real = v.type_info().name().to_string();
    match real.as_str() {
        "INTEGER" => {
            let n: i64 = r.try_get_unchecked(i).unwrap_or_default();
            match tipo {
                // Solo 0 y 1 son booleanos: un 5 o un -1 se conservan.
                TipoLogico::Booleano if n == 0 || n == 1 => Valor::Booleano(n != 0),
                TipoLogico::Decimal => Valor::Decimal(n.to_string()),
                _ => Valor::Entero(n),
            }
        }
        "REAL" => {
            let x: f64 = r.try_get_unchecked(i).unwrap_or(f64::NAN);
            match tipo {
                // Columna DECIMAL guardada como real: el texto más corto
                // que representa el número.
                TipoLogico::Decimal if x.is_finite() => Valor::Decimal(format!("{x:?}").trim_end_matches(".0").to_string()),
                _ => Valor::Real(x),
            }
        }
        "BLOB" => {
            let b: Vec<u8> = r.try_get_unchecked(i).unwrap_or_default();
            // Un UUID guardado como BLOB se queda en binario: así se vuelve a
            // escribir y a buscar con los mismos bytes.
            comun::binario(b, max)
        }
        _ => {
            let t: String = match r.try_get_unchecked(i) {
                Ok(t) => t,
                Err(_) => return comun::binario(r.try_get_unchecked::<Vec<u8>, _>(i).unwrap_or_default(), max),
            };
            texto_tipado(t, tipo, max)
        }
    }
}

/// Texto que puede representar una fecha, un UUID o un JSON según el tipo
/// declarado de la columna. Si no encaja, se queda como texto.
///
/// SQLite guarda el texto tal cual: solo se convierte cuando al volver a
/// escribirlo (ver [`texto_enlazado`]) sale exactamente el mismo texto. Así
/// una clave `2026-01-01T10:00:00` o un UUID en mayúsculas no se reescriben
/// en otra forma y el WHERE de UPDATE y DELETE encuentra la fila leída.
fn texto_tipado(t: String, tipo: TipoLogico, max: usize) -> Valor {
    let convertido = match tipo {
        TipoLogico::Fecha | TipoLogico::FechaHora | TipoLogico::Hora | TipoLogico::FechaHoraZona | TipoLogico::Uuid => {
            Valor::desde_texto(&t, tipo).ok()
        }
        TipoLogico::Json if t.len() <= max || max == 0 => serde_json::from_str(&t).ok().map(Valor::json),
        TipoLogico::Decimal => crate::valor::normalizar_decimal(&t).map(Valor::Decimal),
        _ => None,
    };
    match convertido {
        // El JSON solo cambia los espacios al reescribirlo (con el orden de
        // las claves y los números intactos) y no se usa en los WHERE.
        Some(v @ Valor::Json(_)) => v,
        Some(v) if texto_enlazado(&v).as_deref() == Some(t.as_str()) => v,
        _ => comun::texto(t, max),
    }
}

/// Texto con el que [`enlazar`] escribe un valor (si lo escribe como texto).
fn texto_enlazado(v: &Valor) -> Option<String> {
    Some(match v {
        Valor::Decimal(d) => d.clone(),
        Valor::Fecha(d) => d.format("%Y-%m-%d").to_string(),
        Valor::Hora(t) => t.format("%H:%M:%S%.f").to_string(),
        Valor::FechaHora(t) => t.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
        Valor::FechaHoraZona(t) => t.to_rfc3339(),
        Valor::Uuid(u) => u.to_string(),
        _ => return None,
    })
}

type ConsultaSqlite<'q> = sqlx::query::Query<'q, Sqlite, SqliteArguments<'q>>;

/// Enlaza un valor como parámetro de SQLite.
fn enlazar<'q>(q: ConsultaSqlite<'q>, v: &Valor) -> ConsultaSqlite<'q> {
    match v {
        Valor::Nulo => q.bind(None::<i64>),
        Valor::Booleano(b) => q.bind(i64::from(*b)),
        Valor::Entero(n) => q.bind(*n),
        Valor::EnteroSinSigno(n) => match i64::try_from(*n) {
            Ok(n) => q.bind(n),
            Err(_) => q.bind(n.to_string()),
        },
        Valor::Real(x) => q.bind(*x),
        Valor::Decimal(d) => match d.parse::<i64>() {
            Ok(n) => q.bind(n),
            Err(_) => q.bind(d.clone()),
        },
        Valor::Texto(s) => q.bind(s.clone()),
        Valor::Binario(b) => q.bind(b.clone()),
        Valor::Fecha(d) => q.bind(d.format("%Y-%m-%d").to_string()),
        Valor::Hora(t) => q.bind(t.format("%H:%M:%S%.f").to_string()),
        Valor::FechaHora(t) => q.bind(t.format("%Y-%m-%d %H:%M:%S%.f").to_string()),
        Valor::FechaHoraZona(t) => q.bind(t.to_rfc3339()),
        Valor::Uuid(u) => q.bind(u.to_string()),
        Valor::Json(j) => q.bind(j.to_string()),
        Valor::Lista(_) | Valor::Recortado(_) | Valor::Otro(_) => q.bind(v.mostrar()),
    }
}

#[async_trait]
impl Basica for SesionSqlite {
    fn dialecto_basico(&self) -> Dialecto {
        Dialecto::Sqlite
    }
    fn autocommit(&self) -> bool {
        self.autocommit
    }
    fn transaccion(&self) -> bool {
        self.en_transaccion
    }
    fn poner_transaccion(&mut self, abierta: bool) {
        self.en_transaccion = abierta;
    }

    async fn sentencia(&mut self, sql: &str, parametros: &[Valor], ej: &mut Ejecutor<'_>) -> Result<Fin> {
        let cancelador: Arc<dyn CanceladorServidor> = self.cancelador.clone();
        let declarados = self.tipos_declarados(sql).await;
        let columnas = |f: &SqliteRow| columnas_con(f, declarados.as_deref());
        let fin = {
            let flujo = if parametros.is_empty() {
                self.conexion.fetch_many(sqlx::raw_sql(sql))
            } else {
                let mut q = sqlx::query(sql);
                for p in parametros {
                    q = enlazar(q, p);
                }
                self.conexion.fetch_many(q)
            };
            comun::consumir_sqlx(ej, flujo, |q| q.rows_affected(), columnas, fila, Some(cancelador)).await?
        };
        // Consulta sin filas: las columnas se piden aparte para la cabecera.
        if matches!(fin, Fin::Bien) && !ej.devolvio_conjuntos() && ej.clase() == ClaseSentencia::Lectura {
            if let Ok(d) = (&mut self.conexion).describe(sql).await {
                let cols: Vec<Columna> = d
                    .columns()
                    .iter()
                    .map(|c| Columna::simple(c.name(), c.type_info().name(), tipo_logico(c.type_info().name())))
                    .collect();
                if !cols.is_empty() {
                    ej.columnas(cols).await;
                    ej.fin_conjunto().await;
                }
            }
        }
        Ok(fin)
    }

    async fn simple(&mut self, sql: &str) -> Result<u64> {
        match self.conexion.execute(sqlx::raw_sql(sql)).await {
            Ok(r) => Ok(r.rows_affected()),
            Err(e) => Err(match comun::error_de_sentencia(e) {
                Ok(s) => Error::Servidor(s),
                Err(e) => e,
            }),
        }
    }

    async fn preparada(&mut self, sql: &str, parametros: &[Valor], devolver: bool) -> Result<(u64, Vec<Vec<ColumnaValor>>)> {
        let mut q = sqlx::query(sql);
        for p in parametros {
            q = enlazar(q, p);
        }
        let mut afectadas = 0;
        let mut filas = Vec::new();
        let mut flujo = self.conexion.fetch_many(q);
        loop {
            match flujo.try_next().await {
                Ok(None) => break,
                Ok(Some(sqlx::Either::Left(r))) => afectadas += r.rows_affected(),
                Ok(Some(sqlx::Either::Right(r))) => {
                    if devolver {
                        let cols = columnas(&r);
                        let f = fila(&r, &cols, 0);
                        filas.push(cols.into_iter().map(|c| c.nombre).zip(f.into_vec()).collect());
                    }
                }
                Err(e) => {
                    return Err(match comun::error_de_sentencia(e) {
                        Ok(s) => Error::Servidor(s),
                        Err(e) => e,
                    });
                }
            }
        }
        Ok((afectadas, filas))
    }

    async fn textos(&mut self, sql: &str) -> Result<Vec<FilaTexto>> {
        let filas = self.conexion.fetch_all(sqlx::raw_sql(sql)).await.map_err(comun::error_sqlx)?;
        Ok(filas
            .iter()
            .map(|r| FilaTexto((0..r.len()).map(|i| r.try_get_unchecked::<Option<String>, _>(i).ok().flatten()).collect()))
            .collect())
    }

    async fn consultar_transaccion(&mut self) -> Result<bool> {
        Ok(!self.autocommit_sqlite().await?)
    }
}

#[async_trait]
impl Sesion for SesionSqlite {
    fn motor(&self) -> Motor {
        Motor::Sqlite
    }

    async fn info(&mut self) -> Result<InfoServidor> {
        if let Some(i) = &self.info {
            return Ok(i.clone());
        }
        let version_texto = self.texto_unico("SELECT sqlite_version()").await?.unwrap_or_default();
        let mut partes = version_texto.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
        let version = (partes.next().unwrap_or(0), partes.next().unwrap_or(0));
        let i = InfoServidor {
            motor: Motor::Sqlite,
            version_texto: format!("SQLite {version_texto}"),
            version,
            usuario: String::new(),
            base_actual: Some(self.archivo.display().to_string()),
            esquema_actual: Some("main".into()),
            id_sesion: None,
            zona_horaria: None,
            solo_lectura: self.solo_lectura,
            cifrada: None,
            cifrado_antiguo: false,
        };
        self.info = Some(i.clone());
        Ok(i)
    }

    async fn adjuntas(&mut self) -> Result<Vec<(String, String)>> {
        // main y temp son de la propia conexión; una base en memoria no se
        // puede repetir en otra (su archivo está vacío).
        Ok(self
            .textos("SELECT name, file FROM pragma_database_list WHERE name NOT IN ('main', 'temp') ORDER BY seq")
            .await?
            .iter()
            .filter(|f| !f.s(1).is_empty())
            .map(|f| (f.s(0), f.s(1)))
            .collect())
    }

    async fn adjuntar(&mut self, bases: &[(String, String)]) -> Result<()> {
        let ya = self.nombres_esquemas().await?;
        for (nombre, archivo) in bases.iter().filter(|(n, _)| !ya.contains(n)) {
            self.simple(&format!("ATTACH DATABASE {} AS {}", Dialecto::Sqlite.literal_texto(archivo), Dialecto::Sqlite.citar(nombre)))
                .await?;
        }
        Ok(())
    }

    async fn usar(&mut self, ambito: &Ambito) -> Result<()> {
        if let Ambito::Esquema { esquema, .. } = ambito
            && !self.nombres_esquemas().await?.iter().any(|e| e == esquema)
        {
            return Err(Error::Configuracion(format!("no hay ninguna base adjunta llamada «{esquema}»")));
        }
        Ok(())
    }

    async fn ejecutar(&mut self, peticion: &Peticion, salida: &Salida, control: &Control) -> Result<ResumenEjecucion> {
        comun::ejecutar_script(self, peticion, salida, control).await
    }

    fn cancelador(&self) -> Option<Arc<dyn CanceladorServidor>> {
        Some(self.cancelador.clone())
    }

    async fn empezar(&mut self, aislamiento: Option<Aislamiento>) -> Result<()> {
        // SQLite es siempre serializable: el nivel se acepta y se ignora.
        let _ = aislamiento;
        comun::empezar(self, None).await
    }
    async fn confirmar(&mut self) -> Result<()> {
        comun::confirmar(self).await
    }
    async fn deshacer(&mut self) -> Result<()> {
        comun::deshacer(self).await
    }
    fn en_transaccion(&self) -> bool {
        self.en_transaccion
    }

    async fn bases_de_datos(&mut self) -> Result<Vec<BaseDatos>> {
        let paginas = self.texto_unico("PRAGMA page_count").await?.and_then(|t| t.parse::<u64>().ok());
        let tamano = self.texto_unico("PRAGMA page_size").await?.and_then(|t| t.parse::<u64>().ok());
        let codificacion = self.texto_unico("PRAGMA encoding").await?;
        let nombre = self.archivo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "main".into());
        Ok(vec![BaseDatos {
            nombre,
            propietario: None,
            codificacion,
            intercalacion: None,
            tamano_bytes: paginas.zip(tamano).map(|(a, b)| a * b),
            es_sistema: false,
            accesible: true,
        }])
    }

    async fn esquemas(&mut self, _base: Option<&str>) -> Result<Vec<Esquema>> {
        let mut r = Vec::new();
        for nombre in self.nombres_esquemas().await? {
            let tamano = if nombre == "temp" {
                None
            } else {
                let e = Self::id(&nombre);
                let p = self.texto_unico(&format!("PRAGMA {e}.page_count")).await.ok().flatten().and_then(|t| t.parse::<u64>().ok());
                let t = self.texto_unico(&format!("PRAGMA {e}.page_size")).await.ok().flatten().and_then(|t| t.parse::<u64>().ok());
                p.zip(t).map(|(a, b)| a * b)
            };
            r.push(Esquema { base: None, es_sistema: nombre == "temp", nombre, propietario: None, tamano_bytes: tamano });
        }
        Ok(r)
    }

    async fn objetos(&mut self, ambito: &Ambito, tipos: &[TipoObjeto]) -> Result<Vec<ObjetoResumen>> {
        let esquemas = match ambito {
            Ambito::Esquema { esquema, .. } => vec![esquema.clone()],
            _ => self.nombres_esquemas().await?,
        };
        let mut r = Vec::new();
        for esquema in esquemas {
            let sql = format!(
                "SELECT type, name, tbl_name, sql FROM {}.sqlite_schema WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY type, name",
                Self::id(&esquema)
            );
            let filas = self.textos(&sql).await?;
            let quiere_tamano = tipos.is_empty() || tipos.iter().any(|t| t.tiene_filas());
            let aprox = if quiere_tamano { self.filas_aprox(&esquema).await } else { Default::default() };
            let tamanos = if quiere_tamano { self.tamanos(&esquema).await } else { Default::default() };
            for f in filas {
                let tipo = match f.s(0).as_str() {
                    "table" if f.s(3).to_ascii_uppercase().starts_with("CREATE VIRTUAL") => TipoObjeto::TablaExterna,
                    "table" => TipoObjeto::Tabla,
                    "view" => TipoObjeto::Vista,
                    "index" => TipoObjeto::Indice,
                    "trigger" => TipoObjeto::Disparador,
                    _ => continue,
                };
                if !tipos.is_empty() && !tipos.contains(&tipo) {
                    continue;
                }
                let nombre = f.s(1);
                let es_tabla = tipo == TipoObjeto::Tabla;
                r.push(ObjetoResumen {
                    objeto: RefObjeto { base: None, esquema: Some(esquema.clone()), nombre: nombre.clone(), tipo },
                    comentario: None,
                    filas_aprox: if es_tabla { aprox.get(&nombre).copied() } else { None },
                    tamano_bytes: if es_tabla { tamanos.get(&nombre).copied() } else { None },
                    creado: None,
                    modificado: None,
                    tabla: matches!(tipo, TipoObjeto::Indice | TipoObjeto::Disparador).then(|| f.s(2)),
                });
            }
        }
        Ok(r)
    }

    async fn detalle_tabla(&mut self, objeto: &RefObjeto) -> Result<DetalleTabla> {
        let esquema = Self::esquema_de(objeto.esquema.as_deref());
        let (tipo_txt, sql_tabla, _) = self
            .sql_de(&esquema, &objeto.nombre)
            .await?
            .ok_or_else(|| Error::Configuracion(format!("no existe la tabla «{}»", objeto.nombre)))?;
        let sql_tabla = sql_tabla.unwrap_or_default();
        let tipo = if tipo_txt == "view" { TipoObjeto::Vista } else { TipoObjeto::Tabla };
        let (t, e) = (Self::lit(&objeto.nombre), Self::lit(&esquema));
        // Columnas.
        let filas = self
            .textos(&format!(r#"SELECT cid, name, type, "notnull", dflt_value, pk, hidden FROM pragma_table_xinfo({t}, {e}) ORDER BY cid"#))
            .await?;
        let mut pk: Vec<(i64, String)> = filas.iter().filter(|f| f.n(5).unwrap_or(0) > 0).map(|f| (f.n(5).unwrap_or(0), f.s(1))).collect();
        pk.sort();
        let alias_rowid = pk.len() == 1
            && filas.iter().any(|f| f.s(1) == pk[0].1 && f.s(2).eq_ignore_ascii_case("INTEGER"))
            && !sql_tabla.to_ascii_uppercase().contains("WITHOUT ROWID");
        let columnas: Vec<ColumnaTabla> = filas
            .iter()
            .map(|f| {
                let nombre = f.s(1);
                let declarado = f.s(2);
                let oculta = f.n(6).unwrap_or(0);
                let (longitud, precision, escala) = medidas(&declarado);
                let es_rowid = alias_rowid && pk[0].1 == nombre;
                ColumnaTabla {
                    posicion: f.n(0).unwrap_or(0) as u32 + 1,
                    tipo: tipo_logico_declarado(&declarado),
                    nulable: !f.b(3) && !es_rowid,
                    defecto: f.o(4),
                    autoincremento: es_rowid,
                    generada: matches!(oculta, 2 | 3).then(|| expresion_generada(&sql_tabla, &nombre).unwrap_or_default()),
                    comentario: None,
                    intercalacion: None,
                    longitud,
                    precision,
                    escala,
                    tipo_servidor: declarado,
                    nombre,
                }
            })
            .collect();
        let clave_primaria = (!pk.is_empty()).then(|| ClavePrimaria { nombre: None, columnas: pk.into_iter().map(|(_, n)| n).collect() });
        // Índices (con sus columnas en una consulta).
        let filas = self
            .textos(&format!(
                r#"SELECT il.name, il."unique", il.origin, il.partial, ix.name, ix."desc", m.sql
                   FROM pragma_index_list({t}, {e}) il
                   JOIN pragma_index_xinfo(il.name, {e}) ix
                   LEFT JOIN {}.sqlite_schema m ON m.name = il.name
                   WHERE ix.key = 1 ORDER BY il.seq DESC, ix.seqno"#,
                Self::id(&esquema)
            ))
            .await?;
        let mut indices: Vec<Indice> = Vec::new();
        let mut restricciones: Vec<Restriccion> = Vec::new();
        for f in &filas {
            let nombre = f.s(0);
            if indices.last().is_none_or(|i| i.nombre != nombre) {
                let condicion = if f.b(3) {
                    f.o(6).and_then(|s| {
                        let m = s.to_ascii_uppercase();
                        m.rfind(" WHERE ").map(|i| s[i + 7..].trim().trim_end_matches(';').to_string())
                    })
                } else {
                    None
                };
                if f.s(2) == "u" {
                    restricciones.push(Restriccion { nombre: None, tipo: TipoRestriccion::Unica, columnas: vec![], expresion: None });
                }
                indices.push(Indice {
                    nombre,
                    columnas: vec![],
                    incluidas: vec![],
                    unico: f.b(1),
                    primario: f.s(2) == "pk",
                    metodo: None,
                    condicion,
                    tamano_bytes: None,
                });
            }
            let i = indices.last_mut().expect("recién añadido");
            let expresion = f.o(4).unwrap_or_else(|| "(expresión)".into());
            if f.s(2) == "u"
                && let Some(r) = restricciones.last_mut()
            {
                r.columnas.push(expresion.clone());
            }
            i.columnas.push(ColumnaIndice { expresion, descendente: f.b(5) });
        }
        for (nombre, expresion) in comprobaciones(&sql_tabla) {
            restricciones.push(Restriccion { nombre, tipo: TipoRestriccion::Comprobacion, columnas: vec![], expresion: Some(expresion) });
        }
        // Disparadores.
        let filas = self
            .textos(&format!(
                "SELECT name, sql FROM {}.sqlite_schema WHERE type = 'trigger' AND tbl_name = {t} ORDER BY name",
                Self::id(&esquema)
            ))
            .await?;
        let disparadores = filas
            .iter()
            .map(|f| {
                let sql = f.s(1);
                let (momento, eventos) = momento_y_eventos(&sql);
                Disparador { nombre: f.s(0), tabla: objeto.nombre.clone(), momento, eventos, por_fila: true, activo: true, definicion: Some(sql) }
            })
            .collect();
        let foraneas = if tipo == TipoObjeto::Tabla { self.foraneas(&esquema, Some(&objeto.nombre), None).await? } else { vec![] };
        let referenciada_por = self.foraneas(&esquema, None, Some(&objeto.nombre)).await?;
        let mut opciones = Vec::new();
        let mayus = sql_tabla.to_ascii_uppercase();
        if tipo == TipoObjeto::Tabla {
            let sin_rowid = mayus.contains("WITHOUT ROWID");
            let virtual_ = mayus.starts_with("CREATE VIRTUAL");
            opciones.push(("rowid".into(), if sin_rowid || virtual_ { "no" } else { "sí" }.into()));
            if sin_rowid {
                opciones.push(("WITHOUT ROWID".into(), "sí".into()));
            }
            if mayus.trim_end().trim_end_matches(';').ends_with("STRICT") {
                opciones.push(("STRICT".into(), "sí".into()));
            }
        }
        let filas_aprox = self.filas_aprox(&esquema).await.get(&objeto.nombre).copied();
        let tamano = self.tamanos(&esquema).await.get(&objeto.nombre).copied();
        Ok(DetalleTabla {
            resumen: ObjetoResumen {
                objeto: RefObjeto { base: None, esquema: Some(esquema), nombre: objeto.nombre.clone(), tipo },
                comentario: None,
                filas_aprox,
                tamano_bytes: tamano,
                creado: None,
                modificado: None,
                tabla: None,
            },
            columnas,
            clave_primaria,
            foraneas,
            referenciada_por,
            indices,
            restricciones,
            disparadores,
            definicion_vista: (tipo == TipoObjeto::Vista).then_some(sql_tabla),
            opciones,
        })
    }

    async fn detalle_rutina(&mut self, _objeto: &RefObjeto) -> Result<DetalleRutina> {
        Err(Error::NoSoportado { motor: "SQLite".into(), operacion: "procedimientos y funciones guardados".into() })
    }

    async fn detalle_secuencia(&mut self, _objeto: &RefObjeto) -> Result<DetalleSecuencia> {
        Err(Error::NoSoportado { motor: "SQLite".into(), operacion: "secuencias".into() })
    }

    async fn ddl(&mut self, objeto: &RefObjeto) -> Result<String> {
        let esquema = Self::esquema_de(objeto.esquema.as_deref());
        let (tipo, sql, _) = self
            .sql_de(&esquema, &objeto.nombre)
            .await?
            .ok_or_else(|| Error::Configuracion(format!("no existe «{}»", objeto.nombre)))?;
        let mut r = sql.map(|s| format!("{};\n", s.trim_end_matches(';'))).unwrap_or_default();
        if tipo == "table" {
            let filas = self
                .textos(&format!(
                    "SELECT sql FROM {}.sqlite_schema WHERE tbl_name = {} AND type IN ('index', 'trigger') AND sql IS NOT NULL ORDER BY type, name",
                    Self::id(&esquema),
                    Self::lit(&objeto.nombre)
                ))
                .await?;
            for f in filas {
                r.push('\n');
                r.push_str(f.s(0).trim_end_matches(';'));
                r.push_str(";\n");
            }
        }
        Ok(r)
    }

    async fn catalogo(&mut self, ambito: &Ambito) -> Result<Catalogo> {
        let esquemas = self.nombres_esquemas().await?;
        let elegidos: Vec<String> = match ambito {
            Ambito::Esquema { esquema, .. } => vec![esquema.clone()],
            _ => esquemas.clone(),
        };
        let mut tablas = Vec::new();
        for esquema in elegidos {
            let (e, el) = (Self::id(&esquema), Self::lit(&esquema));
            let filas = self
                .textos(&format!(
                    r#"SELECT m.name, m.type, p.name, p.type, p."notnull", p.pk
                       FROM {e}.sqlite_schema m JOIN pragma_table_xinfo(m.name, {el}) p
                       WHERE m.type IN ('table', 'view') AND m.name NOT LIKE 'sqlite\_%' ESCAPE '\'
                       ORDER BY m.name, p.cid"#
                ))
                .await?;
            let aprox = self.filas_aprox(&esquema).await;
            let mut actual: Option<TablaCat> = None;
            for f in filas {
                let nombre = f.s(0);
                if actual.as_ref().is_none_or(|t| t.tabla.nombre != nombre) {
                    if let Some(t) = actual.take() {
                        tablas.push(t);
                    }
                    actual = Some(TablaCat {
                        tabla: RefTabla::new(Some(&esquema), &nombre),
                        tipo: if f.s(1) == "view" { TipoTablaCat::Vista } else { TipoTablaCat::Tabla },
                        columnas: vec![],
                        foraneas: vec![],
                        filas_aprox: aprox.get(&nombre).copied(),
                        comentario: None,
                    });
                }
                if let Some(t) = actual.as_mut() {
                    t.columnas.push(ColumnaCat {
                        nombre: f.s(2),
                        tipo: f.s(3),
                        nulable: !f.b(4),
                        en_clave_primaria: f.n(5).unwrap_or(0) > 0,
                        comentario: None,
                    });
                }
            }
            if let Some(t) = actual.take() {
                tablas.push(t);
            }
            for fk in self.foraneas(&esquema, None, None).await? {
                if let Some(t) = tablas.iter_mut().find(|t| t.tabla.esquema.as_deref() == Some(&esquema) && t.tabla.nombre == fk.tabla.nombre) {
                    t.foraneas.push(ForaneaCat {
                        nombre: fk.nombre,
                        columnas: fk.columnas,
                        destino: RefTabla::new(Some(&esquema), &fk.destino.nombre),
                        columnas_destino: fk.columnas_destino,
                    });
                }
            }
        }
        Ok(Catalogo {
            dialecto: Dialecto::Sqlite,
            base: None,
            esquema_por_defecto: Some("main".into()),
            ruta_busqueda: vec![],
            esquemas,
            tablas,
            rutinas: vec![],
        })
    }

    async fn contar_filas(&mut self, objeto: &RefObjeto, control: &Control) -> Result<u64> {
        let tabla = Dialecto::Sqlite.calificado(Some(&Self::esquema_de(objeto.esquema.as_deref())), &objeto.nombre);
        let sql = format!("SELECT count(*) FROM {tabla}");
        let cancelador = self.cancelador.clone();
        let consulta = self.conexion.fetch_one(sqlx::raw_sql(&sql));
        tokio::select! {
            r = consulta => {
                let fila = r.map_err(comun::error_sqlx)?;
                Ok(fila.try_get::<i64, _>(0).unwrap_or(0) as u64)
            }
            _ = control.cancelacion.esperar() => {
                let _ = cancelador.cancelar().await;
                Err(Error::Cancelado)
            }
        }
    }

    async fn plan(&mut self, sql: &str, analizar: bool) -> Result<Plan> {
        let sql = sql.trim().trim_end_matches(';');
        let filas = self.textos(&format!("EXPLAIN QUERY PLAN {sql}")).await?;
        let datos: Vec<(i64, i64, String)> = filas.iter().map(|f| (f.n(0).unwrap_or(0), f.n(1).unwrap_or(0), f.s(3))).collect();
        let mut plan = crate::plan::desde_sqlite(&datos)?;
        if analizar {
            let modifica = !crate::sentencias::es_lectura(crate::sentencias::clasificar(Dialecto::Sqlite, sql));
            if modifica {
                self.simple("SAVEPOINT dbcontroler_plan").await?;
            }
            let inicio = Instant::now();
            let (n, error) = {
                let mut n = 0u64;
                let mut flujo = self.conexion.fetch_many(sqlx::raw_sql(sql));
                let mut error = None;
                loop {
                    match flujo.try_next().await {
                        Ok(Some(sqlx::Either::Right(_))) => n += 1,
                        Ok(Some(sqlx::Either::Left(q))) => n += if modifica { q.rows_affected() } else { 0 },
                        Ok(None) => break,
                        Err(e) => {
                            error = Some(e);
                            break;
                        }
                    }
                }
                (n, error)
            };
            let ms = inicio.elapsed().as_secs_f64() * 1000.0;
            if modifica {
                let _ = self.simple("ROLLBACK TO dbcontroler_plan").await;
                let _ = self.simple("RELEASE dbcontroler_plan").await;
            }
            if let Some(e) = error {
                return Err(comun::error_de_sentencia(e).map(Error::Servidor).unwrap_or_else(|e| e));
            }
            plan.analizado = true;
            plan.tiempo_ejecucion_ms = Some(ms);
            plan.raiz.filas_reales = Some(n as f64);
            plan.raiz.tiempo_ms = Some(ms);
        }
        Ok(plan)
    }

    async fn aplicar(&mut self, lote: &LoteCambios) -> Result<ResultadoCambios> {
        comun::aplicar_lote(self, lote).await
    }

    async fn viva(&mut self) -> bool {
        matches!(tokio::time::timeout(Duration::from_secs(5), self.conexion.ping()).await, Ok(Ok(())))
    }

    async fn cerrar(mut self: Box<Self>) -> Result<()> {
        if self.en_transaccion {
            let _ = self.simple("ROLLBACK").await;
        }
        *self.cancelador.manejador.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.conexion.close().await.map_err(comun::error_sqlx)
    }
}

/// Longitud, precisión y escala de un tipo declarado (`VARCHAR(80)`,
/// `DECIMAL(10,2)`).
pub(crate) fn medidas(tipo: &str) -> (Option<u32>, Option<u8>, Option<u8>) {
    let Some(a) = tipo.find('(') else { return (None, None, None) };
    let Some(b) = tipo[a..].find(')') else { return (None, None, None) };
    let dentro: Vec<&str> = tipo[a + 1..a + b].split(',').map(str::trim).collect();
    let mayus = tipo.to_ascii_uppercase();
    if mayus.contains("DEC") || mayus.contains("NUM") {
        (None, dentro.first().and_then(|x| x.parse().ok()), dentro.get(1).and_then(|x| x.parse().ok()))
    } else {
        (dentro.first().and_then(|x| x.parse().ok()), None, None)
    }
}

/// Recorre `sql` saltando textos y comentarios; llama a `f(posición)` en
/// cada carácter significativo. Devuelve la posición donde `f` pidió parar.
fn recorrer(sql: &str, mut f: impl FnMut(usize) -> bool) -> Option<usize> {
    let b = sql.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                i += 1;
            }
            b'[' => {
                while i < b.len() && b[i] != b']' {
                    i += 1;
                }
                i += 1;
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            _ => {
                if f(i) {
                    return Some(i);
                }
                i += 1;
            }
        }
    }
    None
}

/// Contenido del paréntesis que empieza en `abre` (sin los paréntesis).
fn parentesis(sql: &str, abre: usize) -> Option<String> {
    let mut nivel = 0;
    let b = sql.as_bytes();
    let fin = recorrer(&sql[abre..], |i| {
        match b[abre + i] {
            b'(' => nivel += 1,
            b')' => {
                nivel -= 1;
                return nivel == 0;
            }
            _ => {}
        }
        false
    })?;
    Some(sql[abre + 1..abre + fin].trim().to_string())
}

/// Restricciones CHECK de un `CREATE TABLE` (nombre si tienen `CONSTRAINT`).
pub(crate) fn comprobaciones(sql: &str) -> Vec<(Option<String>, String)> {
    let mayus = sql.to_ascii_uppercase();
    let mb = mayus.as_bytes();
    let mut r = Vec::new();
    let mut desde = 0;
    while let Some(p) = recorrer(&mayus[desde..], |i| {
        let j = desde + i;
        // Por bytes: `j` puede caer dentro de un carácter de varios bytes.
        mb[j..].starts_with(b"CHECK") && (j == 0 || !(mb[j - 1].is_ascii_alphanumeric() || mb[j - 1] == b'_'))
    }) {
        let inicio = desde + p;
        let Some(abre) = sql[inicio..].find('(').map(|x| inicio + x) else { break };
        if let Some(expr) = parentesis(sql, abre) {
            // ¿«CONSTRAINT nombre» justo antes?
            let previo: Vec<&str> = sql[..inicio].split_whitespace().rev().take(2).collect();
            let nombre = (previo.len() == 2 && previo[1].eq_ignore_ascii_case("CONSTRAINT"))
                .then(|| previo[0].trim_matches(['"', '`', '[', ']']).to_string());
            r.push((nombre, expr));
        }
        desde = abre + 1;
    }
    r
}

/// Expresión de una columna generada (`… AS (expresión)`).
pub(crate) fn expresion_generada(sql: &str, columna: &str) -> Option<String> {
    let mayus = sql.to_ascii_uppercase();
    let col = columna.to_ascii_uppercase();
    let mut desde = 0;
    while let Some(i) = mayus[desde..].find(&col) {
        let p = desde + i;
        desde = p + col.len();
        let mb = mayus.as_bytes();
        let limite = |j: usize| mb.get(j).is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_'));
        if !(p == 0 || limite(p - 1)) || !limite(p + col.len()) {
            continue;
        }
        let resto = &mayus[p..];
        let fin_def = resto.find(',').unwrap_or(resto.len());
        let def = &resto[..fin_def];
        if let Some(a) = def.find(" AS (").or_else(|| def.find(" AS(")) {
            let abre = p + a + resto[a..].find('(')?;
            return parentesis(sql, abre);
        }
    }
    None
}

/// BEFORE/AFTER/INSTEAD OF y eventos de un CREATE TRIGGER.
pub(crate) fn momento_y_eventos(sql: &str) -> (String, Vec<String>) {
    let p = crate::sentencias::palabras(sql, 30);
    let momento = if p.iter().any(|x| x == "INSTEAD") {
        "INSTEAD OF"
    } else if p.iter().any(|x| x == "BEFORE") {
        "BEFORE"
    } else {
        "AFTER"
    };
    let mut eventos = Vec::new();
    for e in ["INSERT", "UPDATE", "DELETE"] {
        if p.iter().take_while(|x| x.as_str() != "ON").any(|x| x == e) {
            eventos.push(e.to_string());
        }
    }
    (momento.into(), eventos)
}

#[cfg(test)]
mod tests {

    #[test]
    fn check_con_caracteres_no_ascii() {
        // Antes: pánico «byte index … is not a char boundary».
        let r = comprobaciones("CREATE TABLE línea (año INTEGER CHECK (año > 0), ñ TEXT CONSTRAINT c_ñ CHECK (ñ <> ''))");
        assert_eq!(r, vec![(None, "año > 0".to_string()), (Some("c_ñ".to_string()), "ñ <> ''".to_string())]);
    }
    use super::*;

    #[test]
    fn analiza_create_table() {
        let sql = "CREATE TABLE t (a INT CHECK (a > 0), b TEXT, c INT GENERATED ALWAYS AS (a * 2) STORED, CONSTRAINT positivo CHECK (length(b) < 10))";
        let c = comprobaciones(sql);
        assert_eq!(c, vec![(None, "a > 0".into()), (Some("positivo".into()), "length(b) < 10".into())]);
        assert_eq!(expresion_generada(sql, "c").as_deref(), Some("a * 2"));
        assert_eq!(medidas("DECIMAL(10, 2)"), (None, Some(10), Some(2)));
        assert_eq!(medidas("varchar(80)"), (Some(80), None, None));
        assert_eq!(tipo_logico_declarado("VARCHAR(80)"), TipoLogico::Texto);
        assert_eq!(tipo_logico_declarado("BIGINT"), TipoLogico::Entero);
        assert_eq!(tipo_logico_declarado("DOUBLE PRECISION"), TipoLogico::Real);
        let (m, e) = momento_y_eventos("CREATE TRIGGER x BEFORE UPDATE OF a ON t BEGIN SELECT 1; END");
        assert_eq!((m.as_str(), e), ("BEFORE", vec!["UPDATE".to_string()]));
    }
}
