//! PostgreSQL con sqlx.
//!
//! * Conexión: `PgConnectOptions` (socket unix si `host` empieza por `/`),
//!   `ssl_mode` según el perfil, `application_name` y las opciones del
//!   perfil como parámetros de sesión. Solo lectura:
//!   `default_transaction_read_only = on`. En el modo TLS «preferido», si
//!   el acuerdo TLS falla porque el servidor solo ofrece TLS antiguo, se
//!   repite una vez sin cifrar (`crate::tls`), como hace libpq.
//! * Una conexión es de una base: `usar(Ambito::Base)` reconecta.
//! * Sin parámetros se usa el protocolo simple (admite varias sentencias
//!   por petición y devuelve los valores en texto, que se convierten aquí
//!   sin pérdida: `numeric` de cualquier tamaño, matrices, intervalos…).
//!   Con parámetros se usa el protocolo extendido (valores binarios).
//! * Mensajes `NOTICE`: sqlx 0.8 solo los manda a su registro; no llegan
//!   como `EventoEjecucion::Mensaje` (ver DISENO §11).
//! * Cancelar: `pg_cancel_backend(pid)` desde otra conexión.
//! * Introspección: `pg_catalog` (más completo y rápido que
//!   `information_schema`), `reltuples` para filas aproximadas,
//!   `pg_total_relation_size`. El DDL se reconstruye con `format_type`,
//!   `pg_get_constraintdef`, `pg_get_indexdef`, `pg_get_viewdef`,
//!   `pg_get_functiondef` y `pg_get_triggerdef`.
//! * Plan: `EXPLAIN (FORMAT JSON[, ANALYZE, BUFFERS])`; con «analizar» y una
//!   sentencia que modifica, dentro de una transacción que se deshace.
//!
//! Versión mínima: PostgreSQL 11 (`prokind`, `indnkeyatts`); las columnas
//! generadas se leen desde la 12.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use dbcontroler_sql::validacion::ClaseSentencia;
use dbcontroler_sql::{Catalogo, ColumnaCat, Dialecto, ForaneaCat, RefTabla, TablaCat, TipoTablaCat};
use futures::TryStreamExt;
use sqlx::postgres::{PgArguments, PgConnectOptions, PgRow, PgSslMode, PgTypeInfo, PgTypeKind, PgValueFormat};
use sqlx::{Column, ConnectOptions, Connection, Executor, Postgres, Row, TypeInfo, ValueRef};

use super::comun::{self, Basica, Ejecutor, Fin, FilaTexto};
use crate::controlador::{CanceladorServidor, Controlador, DestinoConexion, Sesion};
use crate::edicion::{ColumnaValor, LoteCambios, ResultadoCambios};
use crate::ejecucion::{Aislamiento, Control, Peticion, ResumenEjecucion, Salida};
use crate::introspeccion::{
    Ambito, BaseDatos, ClaveForanea, ClavePrimaria, ColumnaIndice, ColumnaTabla, DetalleRutina, DetalleSecuencia,
    DetalleTabla, Disparador, Esquema, Indice, InfoServidor, ObjetoResumen, ParametroRutina, RefObjeto, Restriccion,
    TipoObjeto, TipoRestriccion,
};
use crate::perfil::ModoTls;
use crate::tls;
use crate::plan::Plan;
use crate::valor::{Columna, Fila, Motor, TipoLogico, Valor};
use crate::{Error, Result};

/// Controlador de PostgreSQL.
#[derive(Debug, Clone, Copy)]
pub struct ControladorPostgres;

/// Sesión PostgreSQL.
pub struct SesionPostgres {
    pub(crate) conexion: sqlx::PgConnection,
    pub(crate) destino: DestinoConexion,
    pub(crate) info: Option<InfoServidor>,
    pub(crate) en_transaccion: bool,
    pub(crate) cancelador: Arc<CanceladorPostgres>,
    /// Va sin cifrar porque el servidor solo ofrece un TLS antiguo (reserva
    /// del modo «preferido»).
    pub(crate) cifrado_antiguo: bool,
}

/// Cancela con `pg_cancel_backend` desde una conexión nueva.
pub struct CanceladorPostgres {
    opciones: PgConnectOptions,
    pid: std::sync::atomic::AtomicI32,
}

#[async_trait]
impl CanceladorServidor for CanceladorPostgres {
    async fn cancelar(&self) -> Result<()> {
        let pid = self.pid.load(std::sync::atomic::Ordering::SeqCst);
        let trabajo = async {
            let mut c = self.opciones.connect().await.map_err(comun::error_sqlx)?;
            c.execute(sqlx::raw_sql(&format!("SELECT pg_cancel_backend({pid})"))).await.map_err(comun::error_sqlx)?;
            let _ = c.close().await;
            Ok(())
        };
        tokio::time::timeout(Duration::from_secs(10), trabajo).await.map_err(|_| Error::TiempoAgotado(10))?
    }
}

/// Opciones de conexión de un destino (con otra base si se indica).
fn opciones(destino: &DestinoConexion, base: Option<&str>) -> PgConnectOptions {
    let p = &destino.perfil;
    let mut o = PgConnectOptions::new()
        .username(if p.usuario.is_empty() { "postgres" } else { &p.usuario })
        .application_name(&destino.nombre_aplicacion);
    o = if destino.host.starts_with('/') { o.socket(&destino.host) } else { o.host(&destino.host) };
    if let Some(puerto) = destino.puerto {
        o = o.port(puerto);
    }
    if let Some(c) = &destino.contrasena {
        o = o.password(c.exponer());
    }
    let base = base.map(str::to_string).unwrap_or_else(|| p.base.clone());
    if !base.is_empty() {
        o = o.database(&base);
    }
    o = o.ssl_mode(match p.tls.modo {
        ModoTls::Desactivado => PgSslMode::Disable,
        ModoTls::Preferido => PgSslMode::Prefer,
        ModoTls::Requerido => PgSslMode::Require,
        ModoTls::VerificarCa => PgSslMode::VerifyCa,
        ModoTls::VerificarTodo => PgSslMode::VerifyFull,
    });
    if let Some(ca) = &p.tls.ca {
        o = o.ssl_root_cert(ca);
    }
    if let Some(c) = &p.tls.certificado {
        o = o.ssl_client_cert(c);
    }
    if let Some(k) = &p.tls.clave {
        o = o.ssl_client_key(k);
    }
    // Solo lo que parece una variable del servidor (un perfil importado
    // podría traer propiedades del controlador JDBC).
    let mut parametros: Vec<(String, String)> = p
        .opciones
        .iter()
        .filter(|(k, _)| k.as_str() != "application_name" && crate::dbeaver::variable_de_sesion(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if p.solo_lectura {
        parametros.push(("default_transaction_read_only".into(), "on".into()));
    }
    if !parametros.is_empty() {
        o = o.options(parametros);
    }
    o.disable_statement_logging()
}

async fn conectar_pg(destino: &DestinoConexion, base: Option<&str>) -> Result<SesionPostgres> {
    // En el modo «preferido», si el servidor solo ofrece un TLS que rustls
    // no admite, se repite una vez sin cifrar (ver `crate::tls`).
    let espera = destino.perfil.espera_conexion_s;
    let ((conexion, o), cifrado_antiguo) = tls::con_reserva(destino.perfil.tls.modo, |sin_tls| {
        let mut o = opciones(destino, base);
        if sin_tls {
            o = o.ssl_mode(PgSslMode::Disable);
        }
        comun::con_espera(espera, async move {
            let c = o.connect().await.map_err(comun::error_sqlx)?;
            Ok((c, o))
        })
    })
    .await?;
    let mut destino = destino.clone();
    if let Some(b) = base {
        destino.perfil.base = b.to_string();
    }
    if cifrado_antiguo {
        // Las reconexiones de esta sesión (cambio de base) van ya sin TLS.
        destino.perfil.tls.modo = ModoTls::Desactivado;
    }
    let cancelador = Arc::new(CanceladorPostgres { opciones: o, pid: std::sync::atomic::AtomicI32::new(0) });
    let mut s = SesionPostgres { conexion, destino, info: None, en_transaccion: false, cancelador, cifrado_antiguo };
    s.info().await?;
    Ok(s)
}

#[async_trait]
impl Controlador for ControladorPostgres {
    fn motor(&self) -> Motor {
        Motor::Postgres
    }
    async fn conectar(&self, destino: &DestinoConexion) -> Result<Box<dyn Sesion>> {
        Ok(Box::new(conectar_pg(destino, None).await?))
    }
}

// ───────────────────────────── Tipos ─────────────────────────────

/// Tipo lógico a partir del nombre del tipo (`int4`, `_text`, `varchar`…).
pub fn tipo_logico(nombre: &str) -> TipoLogico {
    let n = nombre.to_ascii_lowercase();
    if n.starts_with('_') || n.ends_with("[]") {
        return TipoLogico::Lista;
    }
    match n.as_str() {
        "bool" | "boolean" => TipoLogico::Booleano,
        "int2" | "int4" | "int8" | "smallint" | "integer" | "bigint" | "oid" | "xid" | "cid" => TipoLogico::Entero,
        "float4" | "float8" | "real" | "double precision" => TipoLogico::Real,
        "numeric" | "decimal" => TipoLogico::Decimal,
        "text" | "varchar" | "character varying" | "bpchar" | "character" | "char" | "\"char\"" | "name" | "citext" | "unknown" => {
            TipoLogico::Texto
        }
        "bytea" => TipoLogico::Binario,
        "date" => TipoLogico::Fecha,
        "time" | "time without time zone" => TipoLogico::Hora,
        "timestamp" | "timestamp without time zone" => TipoLogico::FechaHora,
        "timestamptz" | "timestamp with time zone" => TipoLogico::FechaHoraZona,
        "interval" => TipoLogico::Intervalo,
        "uuid" => TipoLogico::Uuid,
        "json" | "jsonb" => TipoLogico::Json,
        "xml" => TipoLogico::Xml,
        "point" | "line" | "lseg" | "box" | "path" | "polygon" | "circle" | "geometry" | "geography" => TipoLogico::Geometria,
        _ => TipoLogico::Otro,
    }
}

/// Tipo de los elementos de una matriz (`_int4` → `int4`, `INT4[]` → `int4`).
fn elemento(nombre: &str) -> &str {
    nombre.strip_prefix('_').or_else(|| nombre.strip_suffix("[]")).unwrap_or(nombre)
}

/// Tipos del catálogo que sqlx no conoce y deja «sin resolver» (solo con
/// su oid) cuando llegan por el protocolo simple.
fn nombre_por_oid(oid: u32) -> Option<&'static str> {
    Some(match oid {
        142 => "xml",
        143 => "_xml",
        3614 => "tsvector",
        3643 => "_tsvector",
        3615 => "tsquery",
        3645 => "_tsquery",
        2970 => "txid_snapshot",
        2949 => "_txid_snapshot",
        5038 => "pg_snapshot",
        3220 => "pg_lsn",
        3221 => "_pg_lsn",
        194 => "pg_node_tree",
        5017 => "pg_mcv_list",
        3361 => "pg_ndistinct",
        3402 => "pg_dependencies",
        _ => return None,
    })
}

/// Nombre del tipo sin entrar en pánico: sqlx muestra «?» para los tipos
/// que solo conoce por oid (enumerados, dominios y tipos de extensiones en
/// el protocolo simple, y algunos del catálogo como `xml` o `tsvector`).
fn nombre_tipo(ti: &PgTypeInfo) -> String {
    if !sin_resolver(ti) {
        return ti.name().to_ascii_lowercase();
    }
    match ti.oid().map(|o| o.0) {
        Some(o) => nombre_por_oid(o).map(str::to_string).unwrap_or_else(|| format!("oid {o}")),
        None => "desconocido".into(),
    }
}

/// ¿Es una declaración de tipo sin resolver? Con ellas, `kind()` de sqlx
/// entra en pánico.
fn sin_resolver(ti: &PgTypeInfo) -> bool {
    ti.name() == "?"
}

fn tipo_columna(ti: &PgTypeInfo) -> TipoLogico {
    if sin_resolver(ti) {
        // Enumerados, dominios y tipos de extensiones (citext, hstore,
        // PostGIS…) se tratan como «otro»: el texto se conserva tal cual y
        // al editar se enlaza sin tipo para que el servidor lo convierta.
        return ti.oid().and_then(|o| nombre_por_oid(o.0)).map(tipo_logico).unwrap_or(TipoLogico::Otro);
    }
    match ti.kind() {
        PgTypeKind::Enum(_) => TipoLogico::Texto,
        PgTypeKind::Array(_) => TipoLogico::Lista,
        PgTypeKind::Domain(base) => tipo_columna(base),
        _ => tipo_logico(ti.name()),
    }
}

fn columnas(fila: &PgRow) -> Vec<Columna> {
    fila.columns()
        .iter()
        .map(|c| {
            let ti = c.type_info();
            Columna::simple(c.name(), &nombre_tipo(ti), tipo_columna(ti))
        })
        .collect()
}

fn fila(r: &PgRow, cols: &[Columna], max: usize) -> Fila {
    (0..r.len()).map(|i| valor(r, i, cols.get(i), max)).collect()
}

/// Valor de una celda (en texto o en binario).
fn valor(r: &PgRow, i: usize, col: Option<&Columna>, max: usize) -> Valor {
    let Ok(v) = r.try_get_raw(i) else { return Valor::Nulo };
    if v.is_null() {
        return Valor::Nulo;
    }
    let tipo = col.map(|c| c.tipo).unwrap_or(TipoLogico::Otro);
    let nombre = col.map(|c| c.tipo_servidor.as_str()).unwrap_or("");
    if v.format() == PgValueFormat::Text {
        let t = v.as_str().unwrap_or_default().to_string();
        return desde_texto_pg(t, tipo, nombre, max);
    }
    binario_pg(r, i, tipo, nombre, max)
}

/// Convierte el texto que manda PostgreSQL (protocolo simple).
pub(crate) fn desde_texto_pg(t: String, tipo: TipoLogico, nombre: &str, max: usize) -> Valor {
    match tipo {
        TipoLogico::Booleano => Valor::Booleano(t == "t" || t == "true"),
        TipoLogico::Entero => t.parse().map(Valor::Entero).unwrap_or_else(|_| comun::otro(nombre, t)),
        TipoLogico::Real => match t.as_str() {
            "NaN" => Valor::Real(f64::NAN),
            "Infinity" => Valor::Real(f64::INFINITY),
            "-Infinity" => Valor::Real(f64::NEG_INFINITY),
            _ => t.parse().map(Valor::Real).unwrap_or_else(|_| comun::otro(nombre, t)),
        },
        TipoLogico::Decimal if t.chars().all(|c| c.is_ascii_digit() || c == '-' || c == '.') => Valor::Decimal(t),
        TipoLogico::Texto => comun::texto(t, max),
        TipoLogico::Xml => comun::texto(t, max),
        TipoLogico::Binario => {
            let bytes = t.strip_prefix("\\x").and_then(crate::valor::desde_hex).unwrap_or_else(|| t.into_bytes());
            comun::binario(bytes, max)
        }
        TipoLogico::Fecha => crate::valor::leer_fecha(&t).map(Valor::Fecha).unwrap_or_else(|| comun::otro(nombre, t)),
        TipoLogico::Hora => crate::valor::leer_hora(&t).map(Valor::Hora).unwrap_or_else(|| comun::otro(nombre, t)),
        TipoLogico::FechaHora => crate::valor::leer_fecha_hora(&t).map(Valor::FechaHora).unwrap_or_else(|| comun::otro(nombre, t)),
        TipoLogico::FechaHoraZona => chrono::DateTime::parse_from_str(&t, "%Y-%m-%d %H:%M:%S%.f%#z")
            .map(Valor::FechaHoraZona)
            .unwrap_or_else(|_| comun::otro(nombre, t)),
        TipoLogico::Uuid => uuid::Uuid::parse_str(&t).map(Valor::Uuid).unwrap_or_else(|_| comun::otro(nombre, t)),
        TipoLogico::Json if max == 0 || t.len() <= max => serde_json::from_str(&t).map(Valor::json).unwrap_or(Valor::Texto(t)),
        TipoLogico::Json => comun::texto(t, max),
        TipoLogico::Lista => {
            let elem = tipo_logico(elemento(nombre));
            match crate::valor::leer_lista_postgres(&t, if elem == TipoLogico::Otro { TipoLogico::Texto } else { elem }) {
                Some(l) => l,
                None => comun::otro(nombre, t),
            }
        }
        _ => comun::otro(nombre, t),
    }
}

/// Convierte un valor binario (protocolo extendido) con los decodificadores
/// de sqlx.
fn binario_pg(r: &PgRow, i: usize, tipo: TipoLogico, nombre: &str, max: usize) -> Valor {
    macro_rules! leer {
        ($t:ty) => {
            r.try_get_unchecked::<$t, _>(i).ok()
        };
    }
    let n = nombre.to_ascii_lowercase();
    let v = match tipo {
        TipoLogico::Booleano => leer!(bool).map(Valor::Booleano),
        TipoLogico::Entero => match n.as_str() {
            "int2" => leer!(i16).map(|x| Valor::Entero(x.into())),
            "int4" => leer!(i32).map(|x| Valor::Entero(x.into())),
            "oid" => leer!(sqlx::postgres::types::Oid).map(|x| Valor::Entero(x.0.into())),
            _ => leer!(i64).map(Valor::Entero),
        },
        // Por el texto: 0.1f32 como f64 sería 0.10000000149011612.
        TipoLogico::Real if n == "float4" => leer!(f32).map(|x| Valor::Real(x.to_string().parse().unwrap_or(x.into()))),
        TipoLogico::Real => leer!(f64).map(Valor::Real),
        TipoLogico::Decimal => r.try_get_raw(i).ok().and_then(|v| v.as_bytes().ok().and_then(numeric_binario)).map(|t| {
            if t.chars().all(|c| c.is_ascii_digit() || c == '-' || c == '.') { Valor::Decimal(t) } else { comun::otro(nombre, t) }
        }),
        TipoLogico::Texto | TipoLogico::Xml => leer!(String).map(|t| comun::texto(t, max)),
        TipoLogico::Binario => leer!(Vec<u8>).map(|b| comun::binario(b, max)),
        // ±infinity: los decodificadores de chrono de sqlx entran en pánico.
        TipoLogico::Fecha | TipoLogico::FechaHora | TipoLogico::FechaHoraZona if infinito(r, i).is_some() => {
            infinito(r, i).map(|t| comun::otro(nombre, t.into()))
        }
        TipoLogico::Fecha => leer!(chrono::NaiveDate).map(Valor::Fecha),
        TipoLogico::Hora => leer!(chrono::NaiveTime).map(Valor::Hora),
        TipoLogico::FechaHora => leer!(chrono::NaiveDateTime).map(Valor::FechaHora),
        TipoLogico::FechaHoraZona => leer!(chrono::DateTime<chrono::Utc>).map(|d| Valor::FechaHoraZona(d.fixed_offset())),
        TipoLogico::Otro if n == "inet" || n == "cidr" => {
            r.try_get_raw(i).ok().and_then(|v| v.as_bytes().ok().and_then(|b| inet_binario(b, n == "cidr"))).map(|t| comun::otro(nombre, t))
        }
        TipoLogico::Uuid => leer!(uuid::Uuid).map(Valor::Uuid),
        TipoLogico::Json => leer!(serde_json::Value).map(Valor::json),
        TipoLogico::Intervalo => leer!(sqlx::postgres::types::PgInterval).map(|x| comun::otro(nombre, texto_intervalo(&x))),
        TipoLogico::Lista => match elemento(&n) {
            "int2" => leer!(Vec<Option<i16>>).map(|v| lista(v, |x| Valor::Entero(x.into()))),
            "int4" => leer!(Vec<Option<i32>>).map(|v| lista(v, |x| Valor::Entero(x.into()))),
            "int8" => leer!(Vec<Option<i64>>).map(|v| lista(v, Valor::Entero)),
            "float4" => leer!(Vec<Option<f32>>).map(|v| lista(v, |x| Valor::Real(x.into()))),
            "float8" => leer!(Vec<Option<f64>>).map(|v| lista(v, Valor::Real)),
            "bool" => leer!(Vec<Option<bool>>).map(|v| lista(v, Valor::Booleano)),
            "uuid" => leer!(Vec<Option<uuid::Uuid>>).map(|v| lista(v, Valor::Uuid)),
            "text" | "varchar" | "bpchar" | "name" => leer!(Vec<Option<String>>).map(|v| lista(v, Valor::Texto)),
            // Matrices de fechas sin ±infinity (comprobado en los bytes).
            "date" if !matriz_con_infinito(r, i, 4) => leer!(Vec<Option<chrono::NaiveDate>>).map(|v| lista(v, Valor::Fecha)),
            "timestamp" if !matriz_con_infinito(r, i, 8) => {
                leer!(Vec<Option<chrono::NaiveDateTime>>).map(|v| lista(v, Valor::FechaHora))
            }
            "timestamptz" if !matriz_con_infinito(r, i, 8) => {
                leer!(Vec<Option<chrono::DateTime<chrono::Utc>>>).map(|v| lista(v, |d| Valor::FechaHoraZona(d.fixed_offset())))
            }
            _ => None,
        },
        _ => None,
    };
    v.unwrap_or_else(|| {
        // Tipo sin decodificador: enumerados (su binario es el texto) o
        // bytes en hexadecimal.
        let bytes = r.try_get_raw(i).ok().and_then(|v| v.as_bytes().ok().map(<[u8]>::to_vec)).unwrap_or_default();
        match String::from_utf8(bytes) {
            Ok(t) if tipo == TipoLogico::Texto => comun::texto(t, max),
            Ok(t) if !t.chars().any(char::is_control) => comun::otro(nombre, t),
            Ok(t) => comun::otro(nombre, Valor::Binario(t.into_bytes()).mostrar()),
            Err(e) => comun::otro(nombre, Valor::Binario(e.into_bytes()).mostrar()),
        }
    })
}

/// `infinity` o `-infinity` si el valor binario de una fecha (4 bytes) o
/// de una marca de tiempo (8 bytes) es uno de los extremos.
fn infinito(r: &PgRow, i: usize) -> Option<&'static str> {
    let v = r.try_get_raw(i).ok()?;
    let b = v.as_bytes().ok()?;
    extremo(b)
}

fn extremo(b: &[u8]) -> Option<&'static str> {
    match b.len() {
        4 => match i32::from_be_bytes(b.try_into().ok()?) {
            i32::MAX => Some("infinity"),
            i32::MIN => Some("-infinity"),
            _ => None,
        },
        8 => match i64::from_be_bytes(b.try_into().ok()?) {
            i64::MAX => Some("infinity"),
            i64::MIN => Some("-infinity"),
            _ => None,
        },
        _ => None,
    }
}

/// ¿Tiene la matriz binaria algún elemento ±infinity? (cabecera: ndim,
/// banderas, oid; por dimensión tamaño y límite; luego longitud y bytes).
fn matriz_con_infinito(r: &PgRow, i: usize, ancho: usize) -> bool {
    let Some(b) = r.try_get_raw(i).ok().and_then(|v| v.as_bytes().ok().map(<[u8]>::to_vec)) else { return true };
    let leer = |k: usize| -> Option<i32> { Some(i32::from_be_bytes(b.get(k..k + 4)?.try_into().ok()?)) };
    let Some(ndim) = leer(0) else { return true };
    let mut k = 12 + 8 * ndim.max(0) as usize;
    while k < b.len() {
        let Some(len) = leer(k) else { return true };
        k += 4;
        if len < 0 {
            continue;
        }
        let len = len as usize;
        if len == ancho && b.get(k..k + len).and_then(extremo).is_some() {
            return true;
        }
        k += len;
    }
    false
}

/// Texto de un `inet` o `cidr` en binario: familia, bits, es_cidr,
/// longitud y bytes de la dirección.
fn inet_binario(b: &[u8], cidr: bool) -> Option<String> {
    let (familia, bits, n) = (*b.first()?, *b.get(1)?, *b.get(3)? as usize);
    let dir = b.get(4..4 + n)?;
    let (texto, completo) = match (familia, n) {
        (2, 4) => (std::net::Ipv4Addr::new(dir[0], dir[1], dir[2], dir[3]).to_string(), 32),
        (3, 16) => {
            let a: [u8; 16] = dir.try_into().ok()?;
            (std::net::Ipv6Addr::from(a).to_string(), 128)
        }
        _ => return None,
    };
    Some(if cidr || bits != completo { format!("{texto}/{bits}") } else { texto })
}

fn lista<T>(v: Vec<Option<T>>, f: impl Fn(T) -> Valor) -> Valor {
    Valor::Lista(v.into_iter().map(|x| x.map(&f).unwrap_or(Valor::Nulo)).collect())
}

fn texto_intervalo(x: &sqlx::postgres::types::PgInterval) -> String {
    let mut partes = Vec::new();
    let (anos, meses) = (x.months / 12, x.months % 12);
    if anos != 0 {
        partes.push(format!("{anos} year{}", if anos.abs() == 1 { "" } else { "s" }));
    }
    if meses != 0 {
        partes.push(format!("{meses} mon{}", if meses.abs() == 1 { "" } else { "s" }));
    }
    if x.days != 0 {
        partes.push(format!("{} day{}", x.days, if x.days.abs() == 1 { "" } else { "s" }));
    }
    if x.microseconds != 0 || partes.is_empty() {
        let us = x.microseconds.abs();
        let signo = if x.microseconds < 0 { "-" } else { "" };
        let (h, m, s, f) = (us / 3_600_000_000, us / 60_000_000 % 60, us / 1_000_000 % 60, us % 1_000_000);
        partes.push(if f == 0 { format!("{signo}{h:02}:{m:02}:{s:02}") } else { format!("{signo}{h:02}:{m:02}:{s:02}.{f:06}") });
    }
    partes.join(" ")
}

/// Texto exacto de un `numeric` en binario (dígitos en base 10 000).
pub(crate) fn numeric_binario(b: &[u8]) -> Option<String> {
    let leer = |i: usize| -> Option<i16> { Some(i16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?])) };
    let n = leer(0)? as usize;
    let peso = leer(2)? as i32;
    let signo = leer(4)? as u16;
    let escala = leer(6)? as u16 as usize;
    match signo {
        0xC000 => return Some("NaN".into()),
        0xD000 => return Some("Infinity".into()),
        0xF000 => return Some("-Infinity".into()),
        _ => {}
    }
    let digitos: Vec<i16> = (0..n).map(|k| leer(8 + 2 * k)).collect::<Option<_>>()?;
    let grupo = |k: i32| -> i16 { if k >= 0 { digitos.get(k as usize).copied().unwrap_or(0) } else { 0 } };
    let mut s = String::new();
    if signo == 0x4000 {
        s.push('-');
    }
    if peso < 0 {
        s.push('0');
    } else {
        for k in 0..=peso {
            if k == 0 {
                s.push_str(&grupo(0).to_string());
            } else {
                s.push_str(&format!("{:04}", grupo(k)));
            }
        }
    }
    if escala > 0 {
        let mut f = String::new();
        let mut k = peso + 1;
        while f.len() < escala {
            f.push_str(&format!("{:04}", grupo(k)));
            k += 1;
        }
        f.truncate(escala);
        s.push('.');
        s.push_str(&f);
    }
    if s.starts_with('-') && s[1..].chars().all(|c| c == '0' || c == '.') {
        s.remove(0);
    }
    Some(s)
}

// ───────────────────────────── Parámetros ─────────────────────────────

/// NULL sin tipo: el servidor deduce el tipo del contexto (un NULL de tipo
/// `text` no se podría asignar a una columna entera).
struct NuloSinTipo;

impl sqlx::Type<Postgres> for NuloSinTipo {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(sqlx::postgres::types::Oid(0))
    }
}

impl sqlx::Encode<'_, Postgres> for NuloSinTipo {
    fn encode_by_ref(&self, _: &mut sqlx::postgres::PgArgumentBuffer) -> std::result::Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        Ok(sqlx::encode::IsNull::Yes)
    }
}

type ConsultaPg<'q> = sqlx::query::Query<'q, Postgres, PgArguments>;

/// Enlaza un valor como parámetro de PostgreSQL.
pub(crate) fn enlazar<'q>(q: ConsultaPg<'q>, v: &Valor) -> ConsultaPg<'q> {
    match v {
        Valor::Nulo => q.bind(NuloSinTipo),
        Valor::Booleano(b) => q.bind(*b),
        Valor::Entero(n) => q.bind(*n),
        Valor::EnteroSinSigno(n) => match i64::try_from(*n) {
            Ok(n) => q.bind(n),
            Err(_) => q.bind(rust_decimal::Decimal::from(*n)),
        },
        Valor::Real(x) => q.bind(*x),
        Valor::Decimal(d) => match d.parse::<rust_decimal::Decimal>() {
            Ok(x) => q.bind(x),
            Err(_) => q.bind(d.clone()),
        },
        Valor::Texto(s) => q.bind(s.clone()),
        Valor::Binario(b) => q.bind(b.clone()),
        Valor::Fecha(d) => q.bind(*d),
        Valor::Hora(t) => q.bind(*t),
        Valor::FechaHora(t) => q.bind(*t),
        Valor::FechaHoraZona(t) => q.bind(*t),
        Valor::Uuid(u) => q.bind(*u),
        Valor::Json(j) => q.bind((**j).clone()),
        Valor::Lista(l) => {
            if l.iter().all(|x| matches!(x, Valor::Entero(_) | Valor::Nulo)) {
                q.bind(l.iter().map(|x| if let Valor::Entero(n) = x { Some(*n) } else { None }).collect::<Vec<_>>())
            } else if l.iter().all(|x| matches!(x, Valor::Real(_) | Valor::Nulo)) {
                q.bind(l.iter().map(|x| if let Valor::Real(n) = x { Some(*n) } else { None }).collect::<Vec<_>>())
            } else if l.iter().all(|x| matches!(x, Valor::Booleano(_) | Valor::Nulo)) {
                q.bind(l.iter().map(|x| if let Valor::Booleano(n) = x { Some(*n) } else { None }).collect::<Vec<_>>())
            } else {
                q.bind(l.iter().map(|x| (!x.es_nulo()).then(|| x.mostrar())).collect::<Vec<_>>())
            }
        }
        Valor::Recortado(_) | Valor::Otro(_) => q.bind(v.mostrar()),
    }
}

// ───────────────────────────── Sesión ─────────────────────────────

impl SesionPostgres {
    fn lit(t: &str) -> String {
        Dialecto::Postgres.literal_texto(t)
    }

    fn version(&self) -> u32 {
        self.info.as_ref().map(|i| i.version.0).unwrap_or(11)
    }

    /// Tras cancelar, el servidor manda el error de la sentencia
    /// interrumpida: se consume para que la siguiente orden empiece limpia.
    async fn recuperar(&mut self) {
        for _ in 0..3 {
            if matches!(tokio::time::timeout(Duration::from_secs(10), self.conexion.ping()).await, Ok(Ok(()))) {
                break;
            }
        }
    }

    async fn texto_unico(&mut self, sql: &str) -> Result<Option<String>> {
        Ok(self.textos(sql).await?.into_iter().next().and_then(|f| f.o(0)))
    }

    /// Filtro de esquemas para las consultas de catálogo.
    fn filtro_esquema(columna: &str, ambito: &Ambito) -> String {
        match ambito {
            Ambito::Esquema { esquema, .. } => format!("{columna} = {}", Self::lit(esquema)),
            _ => format!("{columna} NOT IN ('pg_catalog', 'information_schema') AND {columna} NOT LIKE 'pg\\_%'"),
        }
    }

    /// Lleva la sesión a la base `base` si es otra (en PostgreSQL hace falta
    /// otra conexión). Todo lo que lee metadatos de un objeto pasa por aquí:
    /// la sesión puede haberse quedado en otra base al desplegarla en el
    /// árbol, y un objeto con el mismo nombre de esa base no es el pedido.
    ///
    /// Sin base, la del perfil: es la base de la conexión, y la sesión de
    /// metadatos no se queda en otra por haber mirado otra antes.
    async fn asegurar_base(&mut self, base: Option<&str>) -> Result<()> {
        let del_perfil = self.destino.perfil.base.clone();
        if let Some(b) = base.or(Some(del_perfil.as_str())).filter(|b| !b.is_empty())
            && Some(b) != self.info().await?.base_actual.as_deref()
        {
            if self.en_transaccion {
                return Err(Error::Configuracion(format!(
                    "hay una transacción abierta: confírmela o deshágala antes de trabajar en la base «{b}»"
                )));
            }
            self.reconectar_a(b).await?;
        }
        Ok(())
    }

    /// Oid y clase (`relkind`) de una relación (en la base del objeto).
    async fn relacion(&mut self, o: &RefObjeto) -> Result<(String, String)> {
        self.asegurar_base(o.base.as_deref()).await?;
        let esquema = o.esquema.clone().unwrap_or_else(|| "public".into());
        let sql = format!(
            "SELECT c.oid, c.relkind FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {} AND c.relname = {}",
            Self::lit(&esquema),
            Self::lit(&o.nombre)
        );
        let f = self.textos(&sql).await?.into_iter().next().ok_or_else(|| Error::Configuracion(format!("no existe «{esquema}.{}»", o.nombre)))?;
        Ok((f.s(0), f.s(1)))
    }

    async fn reconectar_a(&mut self, base: &str) -> Result<()> {
        let mut nueva = conectar_pg(&self.destino, Some(base)).await?;
        if self.cifrado_antiguo {
            nueva.cifrado_antiguo = true;
            if let Some(i) = nueva.info.as_mut() {
                i.cifrado_antiguo = true;
            }
        }
        let vieja = std::mem::replace(self, nueva);
        let _ = vieja.conexion.close().await;
        Ok(())
    }

    /// Claves foráneas que cumplen `filtro` (sobre `con`, `sn` y `tn`).
    async fn foraneas(&mut self, filtro: &str) -> Result<Vec<ClaveForanea>> {
        let base = self.info.as_ref().and_then(|i| i.base_actual.clone());
        let sql = format!(
            r#"SELECT con.conname, sn.nspname, sc.relname,
                  (SELECT json_agg(a.attname ORDER BY k.o) FROM unnest(con.conkey) WITH ORDINALITY k(n, o)
                     JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.n),
                  tn.nspname, tc.relname,
                  (SELECT json_agg(a.attname ORDER BY k.o) FROM unnest(con.confkey) WITH ORDINALITY k(n, o)
                     JOIN pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k.n),
                  con.confdeltype, con.confupdtype
               FROM pg_constraint con
               JOIN pg_class sc ON sc.oid = con.conrelid JOIN pg_namespace sn ON sn.oid = sc.relnamespace
               JOIN pg_class tc ON tc.oid = con.confrelid JOIN pg_namespace tn ON tn.oid = tc.relnamespace
               WHERE con.contype = 'f' AND {filtro}
               ORDER BY sn.nspname, sc.relname, con.conname"#
        );
        Ok(self
            .textos(&sql)
            .await?
            .into_iter()
            .map(|f| {
                let objeto = |e: String, n: String| RefObjeto { base: base.clone(), esquema: Some(e), nombre: n, tipo: TipoObjeto::Tabla };
                ClaveForanea {
                    nombre: f.o(0),
                    tabla: objeto(f.s(1), f.s(2)),
                    columnas: json_lista(&f.s(3)),
                    destino: objeto(f.s(4), f.s(5)),
                    columnas_destino: json_lista(&f.s(6)),
                    al_borrar: accion(&f.s(7)),
                    al_actualizar: accion(&f.s(8)),
                }
            })
            .collect())
    }
}

/// Quita los paréntesis que envuelven toda la expresión (`((a > 0))`).
fn sin_parentesis(t: &str) -> String {
    let mut t = t.trim();
    while t.starts_with('(') && t.ends_with(')') {
        // ¿El primer paréntesis cierra al final?
        let mut nivel = 0;
        let mut cierra_al_final = true;
        for (i, c) in t.char_indices() {
            match c {
                '(' => nivel += 1,
                ')' => {
                    nivel -= 1;
                    if nivel == 0 && i < t.len() - 1 {
                        cierra_al_final = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !cierra_al_final {
            break;
        }
        t = t[1..t.len() - 1].trim();
    }
    t.to_string()
}

/// Lista JSON de textos.
fn json_lista(t: &str) -> Vec<String> {
    serde_json::from_str::<Vec<Option<String>>>(t).map(|v| v.into_iter().map(Option::unwrap_or_default).collect()).unwrap_or_default()
}

/// Acción referencial de `pg_constraint`.
fn accion(c: &str) -> Option<String> {
    match c {
        "r" => Some("RESTRICT".into()),
        "c" => Some("CASCADE".into()),
        "n" => Some("SET NULL".into()),
        "d" => Some("SET DEFAULT".into()),
        _ => None,
    }
}

#[async_trait]
impl Basica for SesionPostgres {
    fn dialecto_basico(&self) -> Dialecto {
        Dialecto::Postgres
    }
    fn autocommit(&self) -> bool {
        self.destino.perfil.autocommit
    }
    fn transaccion(&self) -> bool {
        self.en_transaccion
    }
    fn poner_transaccion(&mut self, abierta: bool) {
        self.en_transaccion = abierta;
    }

    async fn sentencia(&mut self, sql: &str, parametros: &[Valor], ej: &mut Ejecutor<'_>) -> Result<Fin> {
        let cancelador: Arc<dyn CanceladorServidor> = self.cancelador.clone();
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
        if matches!(fin, Fin::Cancelada | Fin::TiempoAgotado(_)) {
            self.recuperar().await;
        }
        if matches!(fin, Fin::Bien)
            && !ej.devolvio_conjuntos()
            && ej.clase() == ClaseSentencia::Lectura
            && let Ok(d) = (&mut self.conexion).describe(sql).await
        {
            let cols: Vec<Columna> =
                d.columns().iter().map(|c| Columna::simple(c.name(), &nombre_tipo(c.type_info()), tipo_columna(c.type_info()))).collect();
            if !cols.is_empty() {
                ej.columnas(cols).await;
                ej.fin_conjunto().await;
            }
        }
        Ok(fin)
    }

    async fn simple(&mut self, sql: &str) -> Result<u64> {
        match self.conexion.execute(sqlx::raw_sql(sql)).await {
            Ok(r) => Ok(r.rows_affected()),
            Err(e) => Err(comun::error_de_sentencia(e).map(Error::Servidor).unwrap_or_else(|e| e)),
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
                Err(e) => return Err(comun::error_de_sentencia(e).map(Error::Servidor).unwrap_or_else(|e| e)),
            }
        }
        Ok((afectadas, filas))
    }

    async fn textos(&mut self, sql: &str) -> Result<Vec<FilaTexto>> {
        let filas = self
            .conexion
            .fetch_all(sqlx::raw_sql(sql))
            .await
            .map_err(|e| comun::error_de_sentencia(e).map(Error::Servidor).unwrap_or_else(|e| e))?;
        Ok(filas
            .iter()
            .map(|r| FilaTexto((0..r.len()).map(|i| r.try_get_unchecked::<Option<String>, _>(i).ok().flatten()).collect()))
            .collect())
    }

    async fn tipos_edicion(&mut self, tabla: &RefTabla) -> Result<Option<crate::edicion::TiposColumnas>> {
        // Nombre del tipo sin modificadores (`varchar(5)` convertiría
        // recortando sin avisar; `pg_catalog.bpchar` conserva el relleno).
        let sql = format!(
            "SELECT a.attname, quote_ident(n.nspname) || '.' || quote_ident(t.typname) \
             FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid JOIN pg_namespace n ON n.oid = t.typnamespace \
             WHERE a.attrelid = to_regclass({}) AND a.attnum > 0 AND NOT a.attisdropped",
            Self::lit(&tabla.sql(Dialecto::Postgres))
        );
        let filas = self.textos(&sql).await?;
        let tipos: crate::edicion::TiposColumnas = filas.iter().filter_map(|f| Some((f.o(0)?, f.o(1)?))).collect();
        Ok((!tipos.is_empty()).then_some(tipos))
    }

    async fn consultar_transaccion(&mut self) -> Result<bool> {
        // Dentro de una transacción, now() es el inicio de la transacción y
        // no el de la sentencia. Si está abortada, la consulta falla.
        match self.textos("SELECT now() <> statement_timestamp()").await {
            Ok(f) => Ok(f.first().is_some_and(|f| f.b(0))),
            Err(Error::Servidor(e)) if e.sqlstate.as_deref() == Some("25P02") => Ok(true),
            Err(e) => Err(e),
        }
    }
}

#[async_trait]
impl Sesion for SesionPostgres {
    fn motor(&self) -> Motor {
        Motor::Postgres
    }

    async fn info(&mut self) -> Result<InfoServidor> {
        if let Some(i) = &self.info {
            return Ok(i.clone());
        }
        let f = self
            .textos(
                "SELECT version(), current_user, current_database(), current_schema(), pg_backend_pid(), \
                 current_setting('TimeZone'), current_setting('transaction_read_only'), current_setting('server_version_num'), \
                 (SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid())",
            )
            .await?
            .into_iter()
            .next()
            .unwrap_or_default();
        let num = f.n(7).unwrap_or(0);
        let version = if num >= 100_000 { ((num / 10_000) as u32, (num % 10_000) as u32) } else { ((num / 10_000) as u32, (num / 100 % 100) as u32) };
        let pid = f.n(4).unwrap_or(0);
        self.cancelador.pid.store(pid as i32, std::sync::atomic::Ordering::SeqCst);
        let i = InfoServidor {
            motor: Motor::Postgres,
            version_texto: f.s(0),
            version,
            usuario: f.s(1),
            base_actual: f.o(2),
            esquema_actual: f.o(3),
            id_sesion: Some(pid.to_string()),
            zona_horaria: f.o(5),
            solo_lectura: f.s(6) == "on",
            cifrada: f.o(8).map(|x| x == "t" || x == "true"),
            cifrado_antiguo: self.cifrado_antiguo,
        };
        self.info = Some(i.clone());
        Ok(i)
    }

    async fn usar(&mut self, ambito: &Ambito) -> Result<()> {
        let actual = self.info().await?.base_actual.unwrap_or_default();
        let (base, esquema) = match ambito {
            Ambito::Servidor => (None, None),
            Ambito::Base(b) => (Some(b.clone()), None),
            Ambito::Esquema { base, esquema } => (base.clone(), Some(esquema.clone())),
        };
        if let Some(b) = base.filter(|b| *b != actual) {
            if self.en_transaccion {
                return Err(Error::Configuracion("hay una transacción abierta: confírmela o deshágala antes de cambiar de base".into()));
            }
            self.reconectar_a(&b).await?;
        }
        if let Some(e) = esquema {
            let ruta = if e == "public" { Dialecto::Postgres.citar(&e) } else { format!("{}, public", Dialecto::Postgres.citar(&e)) };
            self.simple(&format!("SET search_path TO {ruta}")).await?;
            if let Some(i) = self.info.as_mut() {
                i.esquema_actual = Some(e);
            }
        }
        Ok(())
    }

    async fn ejecutar(&mut self, peticion: &Peticion, salida: &Salida, control: &Control) -> Result<ResumenEjecucion> {
        let r = comun::ejecutar_script(self, peticion, salida, control).await;
        // `SET search_path` (o `SET SCHEMA`) cambia el esquema actual.
        if peticion.sql.to_ascii_uppercase().contains("SCHEMA")
            && let Ok(e) = self.texto_unico("SELECT current_schema()").await
            && let Some(i) = self.info.as_mut()
        {
            i.esquema_actual = e;
        }
        r
    }

    fn cancelador(&self) -> Option<Arc<dyn CanceladorServidor>> {
        Some(self.cancelador.clone())
    }

    async fn empezar(&mut self, aislamiento: Option<Aislamiento>) -> Result<()> {
        comun::empezar(self, aislamiento).await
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
        let filas = self
            .textos(
                "SELECT d.datname, pg_get_userbyid(d.datdba), pg_encoding_to_char(d.encoding), d.datcollate, \
                 CASE WHEN has_database_privilege(d.datname, 'CONNECT') THEN pg_database_size(d.datname) END, \
                 d.datistemplate, d.datallowconn AND has_database_privilege(d.datname, 'CONNECT') \
                 FROM pg_database d ORDER BY d.datistemplate, d.datname",
            )
            .await?;
        Ok(filas
            .iter()
            .map(|f| BaseDatos {
                nombre: f.s(0),
                propietario: f.o(1),
                codificacion: f.o(2),
                intercalacion: f.o(3),
                tamano_bytes: f.u(4),
                es_sistema: f.b(5),
                accesible: f.b(6),
            })
            .collect())
    }

    async fn esquemas(&mut self, base: Option<&str>) -> Result<Vec<Esquema>> {
        // Sin base, los de la base del perfil (no los de la última base
        // que se haya mirado).
        let base = base.or(Some(self.destino.perfil.base.as_str())).filter(|b| !b.is_empty()).map(str::to_string);
        let base = base.as_deref();
        let actual = self.info().await?.base_actual;
        if let Some(b) = base
            && Some(b) != actual.as_deref()
        {
            // Otra base: hace falta otra conexión.
            let mut otra = conectar_pg(&self.destino, Some(b)).await?;
            let r = otra.esquemas(None).await;
            let _ = otra.conexion.close().await;
            return r;
        }
        let filas = self
            .textos(
                "SELECT n.nspname, pg_get_userbyid(n.nspowner), n.nspname IN ('pg_catalog', 'information_schema'), \
                 (SELECT sum(pg_total_relation_size(c.oid)) FROM pg_class c WHERE c.relnamespace = n.oid AND c.relkind IN ('r', 'm', 'p')) \
                 FROM pg_namespace n WHERE n.nspname NOT LIKE 'pg\\_toast%' AND n.nspname NOT LIKE 'pg\\_temp\\_%' \
                 ORDER BY 3, 1",
            )
            .await?;
        Ok(filas
            .iter()
            .map(|f| Esquema { base: actual.clone(), nombre: f.s(0), propietario: f.o(1), es_sistema: f.b(2), tamano_bytes: f.u(3) })
            .collect())
    }

    async fn objetos(&mut self, ambito: &Ambito, tipos: &[TipoObjeto]) -> Result<Vec<ObjetoResumen>> {
        match ambito {
            Ambito::Base(b) | Ambito::Esquema { base: Some(b), .. } => self.asegurar_base(Some(b)).await?,
            _ => self.asegurar_base(None).await?,
        }
        let base = self.info().await?.base_actual;
        let quiere = |t: TipoObjeto| tipos.is_empty() || tipos.contains(&t);
        let mut r = Vec::new();
        let objeto = |e: String, n: String, t: TipoObjeto| RefObjeto { base: base.clone(), esquema: Some(e), nombre: n, tipo: t };
        let vacio = |o: RefObjeto| ObjetoResumen { objeto: o, comentario: None, filas_aprox: None, tamano_bytes: None, creado: None, modificado: None, tabla: None };
        let kinds: Vec<&str> = [
            (TipoObjeto::Tabla, "'r','p'"),
            (TipoObjeto::Vista, "'v'"),
            (TipoObjeto::VistaMaterializada, "'m'"),
            (TipoObjeto::TablaExterna, "'f'"),
            (TipoObjeto::Secuencia, "'S'"),
            (TipoObjeto::Indice, "'i','I'"),
        ]
        .iter()
        .filter(|(t, _)| quiere(*t))
        .map(|(_, k)| *k)
        .collect();
        if !kinds.is_empty() {
            let sql = format!(
                "SELECT c.relkind, n.nspname, c.relname, obj_description(c.oid, 'pg_class'), \
                 CASE WHEN c.reltuples >= 0 AND c.relkind IN ('r','p','m','f') THEN c.reltuples::bigint END, \
                 CASE WHEN c.relkind IN ('r','p','m') THEN pg_total_relation_size(c.oid) WHEN c.relkind IN ('i','I') THEN pg_relation_size(c.oid) END, \
                 t.relname \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_index i ON i.indexrelid = c.oid LEFT JOIN pg_class t ON t.oid = i.indrelid \
                 WHERE c.relkind IN ({}) AND NOT c.relispartition AND {} ORDER BY n.nspname, c.relname",
                kinds.join(","),
                Self::filtro_esquema("n.nspname", ambito)
            );
            for f in self.textos(&sql).await? {
                let tipo = match f.s(0).as_str() {
                    "r" | "p" => TipoObjeto::Tabla,
                    "v" => TipoObjeto::Vista,
                    "m" => TipoObjeto::VistaMaterializada,
                    "f" => TipoObjeto::TablaExterna,
                    "S" => TipoObjeto::Secuencia,
                    _ => TipoObjeto::Indice,
                };
                r.push(ObjetoResumen {
                    objeto: objeto(f.s(1), f.s(2), tipo),
                    comentario: f.o(3),
                    filas_aprox: f.u(4),
                    tamano_bytes: f.u(5),
                    creado: None,
                    modificado: None,
                    tabla: f.o(6),
                });
            }
        }
        if quiere(TipoObjeto::Funcion) || quiere(TipoObjeto::Procedimiento) {
            let sql = format!(
                "SELECT p.prokind, n.nspname, p.proname, obj_description(p.oid, 'pg_proc') FROM pg_proc p \
                 JOIN pg_namespace n ON n.oid = p.pronamespace \
                 WHERE p.prokind IN ('f', 'p') AND {} \
                 AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = p.oid AND d.deptype = 'e') ORDER BY 2, 3",
                Self::filtro_esquema("n.nspname", ambito)
            );
            for f in self.textos(&sql).await? {
                let tipo = if f.s(0) == "p" { TipoObjeto::Procedimiento } else { TipoObjeto::Funcion };
                if !quiere(tipo) {
                    continue;
                }
                let o = objeto(f.s(1), f.s(2), tipo);
                if r.iter().any(|x: &ObjetoResumen| x.objeto == o) {
                    continue; // sobrecargas: una entrada por nombre
                }
                let mut x = vacio(o);
                x.comentario = f.o(3);
                r.push(x);
            }
        }
        if quiere(TipoObjeto::Disparador) {
            let sql = format!(
                "SELECT n.nspname, t.tgname, c.relname FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace WHERE NOT t.tgisinternal AND {} ORDER BY 1, 2",
                Self::filtro_esquema("n.nspname", ambito)
            );
            for f in self.textos(&sql).await? {
                let mut x = vacio(objeto(f.s(0), f.s(1), TipoObjeto::Disparador));
                x.tabla = f.o(2);
                r.push(x);
            }
        }
        if quiere(TipoObjeto::Tipo) {
            let sql = format!(
                "SELECT n.nspname, t.typname, obj_description(t.oid, 'pg_type') FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
                 WHERE (t.typtype IN ('e', 'd') OR (t.typtype = 'c' AND (SELECT c.relkind FROM pg_class c WHERE c.oid = t.typrelid) = 'c')) \
                 AND {} AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = t.oid AND d.deptype = 'e') ORDER BY 1, 2",
                Self::filtro_esquema("n.nspname", ambito)
            );
            for f in self.textos(&sql).await? {
                let mut x = vacio(objeto(f.s(0), f.s(1), TipoObjeto::Tipo));
                x.comentario = f.o(2);
                r.push(x);
            }
        }
        if quiere(TipoObjeto::Extension) && !matches!(ambito, Ambito::Esquema { .. }) {
            for f in self.textos("SELECT n.nspname, e.extname, e.extversion FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace ORDER BY 2").await? {
                let mut x = vacio(objeto(f.s(0), f.s(1), TipoObjeto::Extension));
                x.comentario = f.o(2).map(|v| format!("versión {v}"));
                r.push(x);
            }
        }
        Ok(r)
    }

    async fn detalle_tabla(&mut self, objeto: &RefObjeto) -> Result<DetalleTabla> {
        let (oid, relkind) = self.relacion(objeto).await?;
        let generada = if self.version() >= 12 { "a.attgenerated" } else { "''::text" };
        let filas = self
            .textos(&format!(
                "SELECT a.attnum, a.attname, format_type(a.atttypid, a.atttypmod), t.typname, NOT a.attnotnull, \
                 pg_get_expr(d.adbin, d.adrelid), a.attidentity, {generada}, col_description(a.attrelid, a.attnum), \
                 CASE WHEN a.attcollation <> t.typcollation THEN co.collname END, t.typtype \
                 FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid \
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 LEFT JOIN pg_collation co ON co.oid = a.attcollation \
                 WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
            ))
            .await?;
        let columnas: Vec<ColumnaTabla> = filas
            .iter()
            .map(|f| {
                let tipo_servidor = f.s(2);
                let (longitud, precision, escala) = super::sqlite::medidas(&tipo_servidor);
                let defecto = f.o(5);
                let es_generada = f.s(7) == "s";
                let tipo = match f.s(10).as_str() {
                    "e" => TipoLogico::Texto,
                    _ => tipo_logico(&f.s(3)),
                };
                ColumnaTabla {
                    posicion: f.n(0).unwrap_or(0) as u32,
                    nombre: f.s(1),
                    tipo,
                    nulable: f.b(4),
                    autoincremento: matches!(f.s(6).as_str(), "a" | "d") || defecto.as_deref().is_some_and(|d| d.starts_with("nextval(")),
                    generada: if es_generada { defecto.clone() } else { None },
                    defecto: if es_generada { None } else { defecto },
                    comentario: f.o(8),
                    intercalacion: f.o(9),
                    longitud,
                    precision,
                    escala,
                    tipo_servidor,
                }
            })
            .collect();
        // Restricciones (clave primaria, únicas, CHECK y EXCLUDE).
        let filas = self
            .textos(&format!(
                "SELECT con.conname, con.contype, pg_get_constraintdef(con.oid, true), \
                 (SELECT json_agg(a.attname ORDER BY k.o) FROM unnest(con.conkey) WITH ORDINALITY k(n, o) \
                    JOIN pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k.n) \
                 FROM pg_constraint con WHERE con.conrelid = {oid} AND con.contype IN ('p', 'u', 'c', 'x') ORDER BY con.contype, con.conname"
            ))
            .await?;
        let mut clave_primaria = None;
        let mut restricciones = Vec::new();
        for f in &filas {
            let cols = json_lista(&f.s(3));
            match f.s(1).as_str() {
                "p" => clave_primaria = Some(ClavePrimaria { nombre: f.o(0), columnas: cols }),
                "u" => restricciones.push(Restriccion { nombre: f.o(0), tipo: TipoRestriccion::Unica, columnas: cols, expresion: f.o(2) }),
                "c" => {
                    let def = f.s(2);
                    let expr = sin_parentesis(def.strip_prefix("CHECK ").unwrap_or(&def));
                    restricciones.push(Restriccion { nombre: f.o(0), tipo: TipoRestriccion::Comprobacion, columnas: cols, expresion: Some(expr) })
                }
                _ => restricciones.push(Restriccion { nombre: f.o(0), tipo: TipoRestriccion::Exclusion, columnas: cols, expresion: f.o(2) }),
            }
        }
        let nkey = if self.version() >= 11 { "i.indnkeyatts" } else { "i.indnatts" };
        let filas = self
            .textos(&format!(
                "SELECT ic.relname, i.indisunique, i.indisprimary, am.amname, pg_get_expr(i.indpred, i.indrelid), pg_relation_size(ic.oid), \
                 (SELECT json_agg(pg_get_indexdef(i.indexrelid, k::int, true) ORDER BY k) FROM generate_series(1, {nkey}) k), \
                 (SELECT json_agg(pg_get_indexdef(i.indexrelid, k::int, true) ORDER BY k) FROM generate_series({nkey} + 1, i.indnatts) k), \
                 (SELECT json_agg((i.indoption[k - 1] & 1) = 1 ORDER BY k) FROM generate_series(1, {nkey}) k) \
                 FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid JOIN pg_am am ON am.oid = ic.relam \
                 WHERE i.indrelid = {oid} ORDER BY i.indisprimary DESC, ic.relname"
            ))
            .await?;
        let indices = filas
            .iter()
            .map(|f| {
                let cols = json_lista(&f.s(6));
                let desc: Vec<bool> = serde_json::from_str(&f.s(8)).unwrap_or_default();
                Indice {
                    nombre: f.s(0),
                    columnas: cols
                        .into_iter()
                        .enumerate()
                        .map(|(k, expresion)| ColumnaIndice { expresion, descendente: desc.get(k).copied().unwrap_or(false) })
                        .collect(),
                    incluidas: json_lista(&f.s(7)),
                    unico: f.b(1),
                    primario: f.b(2),
                    metodo: f.o(3),
                    condicion: f.o(4).map(|c| sin_parentesis(&c)),
                    tamano_bytes: f.u(5),
                }
            })
            .collect();
        let foraneas = self.foraneas(&format!("con.conrelid = {oid}")).await?;
        let referenciada_por = self.foraneas(&format!("con.confrelid = {oid}")).await?;
        let filas = self
            .textos(&format!(
                "SELECT t.tgname, t.tgtype, t.tgenabled <> 'D', pg_get_triggerdef(t.oid, true) FROM pg_trigger t \
                 WHERE t.tgrelid = {oid} AND NOT t.tgisinternal ORDER BY t.tgname"
            ))
            .await?;
        let disparadores = filas
            .iter()
            .map(|f| {
                let t = f.n(1).unwrap_or(0);
                let mut eventos = Vec::new();
                for (bit, e) in [(4, "INSERT"), (16, "UPDATE"), (8, "DELETE"), (32, "TRUNCATE")] {
                    if t & bit != 0 {
                        eventos.push(e.to_string());
                    }
                }
                Disparador {
                    nombre: f.s(0),
                    tabla: objeto.nombre.clone(),
                    momento: if t & 64 != 0 { "INSTEAD OF" } else if t & 2 != 0 { "BEFORE" } else { "AFTER" }.into(),
                    eventos,
                    por_fila: t & 1 != 0,
                    activo: f.b(2),
                    definicion: f.o(3),
                }
            })
            .collect();
        let f = self
            .textos(&format!(
                "SELECT obj_description(c.oid, 'pg_class'), CASE WHEN c.reltuples >= 0 THEN c.reltuples::bigint END, \
                 pg_total_relation_size(c.oid), CASE WHEN c.relkind IN ('v', 'm') THEN pg_get_viewdef(c.oid, true) END, \
                 array_to_string(c.reloptions, ', '), ts.spcname, c.relpersistence, \
                 CASE WHEN c.relkind = 'p' THEN pg_get_partkeydef(c.oid) END, n.nspname \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace LEFT JOIN pg_tablespace ts ON ts.oid = c.reltablespace WHERE c.oid = {oid}"
            ))
            .await?
            .into_iter()
            .next()
            .unwrap_or_default();
        let mut opciones = Vec::new();
        if let Some(o) = f.nv(4) {
            opciones.push(("WITH".into(), o));
        }
        if let Some(t) = f.nv(5) {
            opciones.push(("TABLESPACE".into(), t));
        }
        if f.s(6) == "u" {
            opciones.push(("UNLOGGED".into(), "sí".into()));
        }
        if let Some(p) = f.nv(7) {
            opciones.push(("PARTITION BY".into(), p));
        }
        let tipo = match relkind.as_str() {
            "v" => TipoObjeto::Vista,
            "m" => TipoObjeto::VistaMaterializada,
            "f" => TipoObjeto::TablaExterna,
            _ => TipoObjeto::Tabla,
        };
        Ok(DetalleTabla {
            resumen: ObjetoResumen {
                objeto: RefObjeto { base: self.info.as_ref().and_then(|i| i.base_actual.clone()), esquema: f.o(8), nombre: objeto.nombre.clone(), tipo },
                comentario: f.o(0),
                filas_aprox: f.u(1),
                tamano_bytes: f.u(2),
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
            definicion_vista: f.o(3),
            opciones,
        })
    }

    async fn detalle_rutina(&mut self, objeto: &RefObjeto) -> Result<DetalleRutina> {
        self.asegurar_base(objeto.base.as_deref()).await?;
        let esquema = objeto.esquema.clone().unwrap_or_else(|| "public".into());
        let f = self
            .textos(&format!(
                "SELECT p.prokind, l.lanname, pg_get_function_result(p.oid), pg_get_functiondef(p.oid), obj_description(p.oid, 'pg_proc'), \
                 p.provolatile, \
                 (SELECT json_agg(json_build_array(COALESCE(p.proargnames[k], ''), \
                    format_type(COALESCE(p.proallargtypes[k], p.proargtypes[k - 1]), NULL), COALESCE(p.proargmodes[k], 'i')) ORDER BY k) \
                  FROM generate_series(1, COALESCE(array_length(p.proallargtypes, 1), p.pronargs::int)) k) \
                 FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace JOIN pg_language l ON l.oid = p.prolang \
                 WHERE n.nspname = {} AND p.proname = {} AND p.prokind IN ('f', 'p') ORDER BY p.oid LIMIT 1",
                Self::lit(&esquema),
                Self::lit(&objeto.nombre)
            ))
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| Error::Configuracion(format!("no existe la rutina «{}»", objeto.nombre)))?;
        let args: Vec<(String, String, String)> = serde_json::from_str(&f.s(6)).unwrap_or_default();
        let parametros = args
            .into_iter()
            .filter(|(_, _, m)| m != "t")
            .map(|(n, t, m)| ParametroRutina {
                nombre: (!n.is_empty()).then_some(n),
                tipo: t,
                modo: match m.as_str() {
                    "o" => "OUT",
                    "b" => "INOUT",
                    "v" => "VARIADIC",
                    _ => "IN",
                }
                .into(),
                defecto: None,
            })
            .collect();
        let tipo = if f.s(0) == "p" { TipoObjeto::Procedimiento } else { TipoObjeto::Funcion };
        Ok(DetalleRutina {
            objeto: RefObjeto { tipo, esquema: Some(esquema), ..objeto.clone() },
            parametros,
            retorno: f.nv(2),
            lenguaje: f.o(1),
            determinista: Some(f.s(5) == "i"),
            definicion: f.o(3),
            comentario: f.o(4),
        })
    }

    async fn detalle_secuencia(&mut self, objeto: &RefObjeto) -> Result<DetalleSecuencia> {
        let (oid, _) = self.relacion(objeto).await?;
        let f = self
            .textos(&format!(
                "SELECT format_type(s.seqtypid, NULL), s.seqstart, s.seqincrement, s.seqmin, s.seqmax, s.seqcycle, \
                 CASE WHEN has_sequence_privilege({oid}, 'SELECT') THEN pg_sequence_last_value({oid}) END, \
                 (SELECT t.relname || '.' || a.attname FROM pg_depend d JOIN pg_class t ON t.oid = d.refobjid \
                    JOIN pg_attribute a ON a.attrelid = d.refobjid AND a.attnum = d.refobjsubid \
                  WHERE d.objid = {oid} AND d.classid = 'pg_class'::regclass AND d.deptype IN ('a', 'i') LIMIT 1) \
                 FROM pg_sequence s WHERE s.seqrelid = {oid}"
            ))
            .await?
            .into_iter()
            .next()
            .unwrap_or_default();
        Ok(DetalleSecuencia {
            objeto: objeto.clone(),
            tipo: f.o(0),
            ultimo: f.n(6),
            inicio: f.n(1).unwrap_or(1),
            incremento: f.n(2).unwrap_or(1),
            minimo: f.n(3),
            maximo: f.n(4),
            ciclica: f.b(5),
            propietaria: f.o(7),
        })
    }

    async fn ddl(&mut self, objeto: &RefObjeto) -> Result<String> {
        self.asegurar_base(objeto.base.as_deref()).await?;
        let d = Dialecto::Postgres;
        let esquema = objeto.esquema.clone().unwrap_or_else(|| "public".into());
        let nombre = d.calificado(Some(&esquema), &objeto.nombre);
        match objeto.tipo {
            TipoObjeto::Tabla | TipoObjeto::TablaExterna => {
                let det = self.detalle_tabla(objeto).await?;
                let (oid, _) = self.relacion(objeto).await?;
                let filas = self
                    .textos(&format!("SELECT a.attname, a.attidentity FROM pg_attribute a WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped"))
                    .await?;
                let identidad = |c: &str| filas.iter().find(|f| f.s(0) == c).map(|f| f.s(1)).unwrap_or_default();
                let mut lineas: Vec<String> = det
                    .columnas
                    .iter()
                    .map(|c| {
                        let mut l = format!("    {} {}", d.citar_si_hace_falta(&c.nombre), c.tipo_servidor);
                        if let Some(co) = &c.intercalacion {
                            l.push_str(&format!(" COLLATE {}", d.citar(co)));
                        }
                        match identidad(&c.nombre).as_str() {
                            "a" => l.push_str(" GENERATED ALWAYS AS IDENTITY"),
                            "d" => l.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
                            _ => {}
                        }
                        if let Some(g) = &c.generada {
                            l.push_str(&format!(" GENERATED ALWAYS AS ({g}) STORED"));
                        }
                        if let Some(def) = &c.defecto {
                            l.push_str(&format!(" DEFAULT {def}"));
                        }
                        if !c.nulable {
                            l.push_str(" NOT NULL");
                        }
                        l
                    })
                    .collect();
                let restricciones = self
                    .textos(&format!(
                        "SELECT con.conname, pg_get_constraintdef(con.oid, true) FROM pg_constraint con WHERE con.conrelid = {oid} \
                         ORDER BY CASE con.contype WHEN 'p' THEN 0 WHEN 'u' THEN 1 WHEN 'c' THEN 2 WHEN 'f' THEN 3 ELSE 4 END, con.conname"
                    ))
                    .await?;
                for f in restricciones {
                    lineas.push(format!("    CONSTRAINT {} {}", d.citar_si_hace_falta(&f.s(0)), f.s(1)));
                }
                let externa = if objeto.tipo == TipoObjeto::TablaExterna { "FOREIGN " } else { "" };
                let mut s = format!("CREATE {externa}TABLE {nombre} (\n{}\n)", lineas.join(",\n"));
                for (k, v) in &det.opciones {
                    match k.as_str() {
                        "PARTITION BY" => s.push_str(&format!("\nPARTITION BY {v}")),
                        "WITH" => s.push_str(&format!("\nWITH ({v})")),
                        "TABLESPACE" => s.push_str(&format!("\nTABLESPACE {}", d.citar_si_hace_falta(v))),
                        _ => {}
                    }
                }
                s.push_str(";\n");
                let indices = self
                    .textos(&format!(
                        "SELECT pg_get_indexdef(i.indexrelid) FROM pg_index i WHERE i.indrelid = {oid} \
                         AND NOT EXISTS (SELECT 1 FROM pg_constraint c WHERE c.conindid = i.indexrelid AND c.conrelid = {oid}) ORDER BY 1"
                    ))
                    .await?;
                for f in indices {
                    s.push_str(&format!("{};\n", f.s(0)));
                }
                if let Some(c) = &det.resumen.comentario {
                    s.push_str(&format!("COMMENT ON TABLE {nombre} IS {};\n", d.literal_texto(c)));
                }
                for c in &det.columnas {
                    if let Some(com) = &c.comentario {
                        s.push_str(&format!("COMMENT ON COLUMN {nombre}.{} IS {};\n", d.citar_si_hace_falta(&c.nombre), d.literal_texto(com)));
                    }
                }
                for t in &det.disparadores {
                    if let Some(def) = &t.definicion {
                        s.push_str(&format!("{def};\n"));
                    }
                }
                Ok(s)
            }
            TipoObjeto::Vista | TipoObjeto::VistaMaterializada => {
                let det = self.detalle_tabla(objeto).await?;
                let def = det.definicion_vista.unwrap_or_default();
                let def = def.trim().trim_end_matches(';');
                let mut s = if det.resumen.objeto.tipo == TipoObjeto::Vista {
                    format!("CREATE OR REPLACE VIEW {nombre} AS\n{def};\n")
                } else {
                    format!("CREATE MATERIALIZED VIEW {nombre} AS\n{def};\n")
                };
                if det.resumen.objeto.tipo == TipoObjeto::VistaMaterializada {
                    let (oid, _) = self.relacion(objeto).await?;
                    for f in self.textos(&format!("SELECT pg_get_indexdef(indexrelid) FROM pg_index WHERE indrelid = {oid} ORDER BY 1")).await? {
                        s.push_str(&format!("{};\n", f.s(0)));
                    }
                }
                if let Some(c) = det.resumen.comentario {
                    s.push_str(&format!("COMMENT ON VIEW {nombre} IS {};\n", d.literal_texto(&c)));
                }
                Ok(s)
            }
            TipoObjeto::Funcion | TipoObjeto::Procedimiento => {
                let r = self.detalle_rutina(objeto).await?;
                Ok(format!("{};\n", r.definicion.unwrap_or_default().trim_end()))
            }
            TipoObjeto::Secuencia => {
                let s = self.detalle_secuencia(objeto).await?;
                let mut t = format!("CREATE SEQUENCE {nombre}");
                if let Some(tipo) = &s.tipo {
                    t.push_str(&format!(" AS {tipo}"));
                }
                t.push_str(&format!(" INCREMENT BY {}", s.incremento));
                if let Some(m) = s.minimo {
                    t.push_str(&format!(" MINVALUE {m}"));
                }
                if let Some(m) = s.maximo {
                    t.push_str(&format!(" MAXVALUE {m}"));
                }
                t.push_str(&format!(" START WITH {}{};\n", s.inicio, if s.ciclica { " CYCLE" } else { " NO CYCLE" }));
                Ok(t)
            }
            TipoObjeto::Indice => self
                .texto_unico(&format!(
                    "SELECT pg_get_indexdef(c.oid) || ';' FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {} AND c.relname = {}",
                    Self::lit(&esquema),
                    Self::lit(&objeto.nombre)
                ))
                .await?
                .map(|s| format!("{s}\n"))
                .ok_or_else(|| Error::Configuracion(format!("no existe el índice «{}»", objeto.nombre))),
            TipoObjeto::Disparador => self
                .texto_unico(&format!(
                    "SELECT pg_get_triggerdef(t.oid, true) || ';' FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid \
                     JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {} AND t.tgname = {}",
                    Self::lit(&esquema),
                    Self::lit(&objeto.nombre)
                ))
                .await?
                .map(|s| format!("{s}\n"))
                .ok_or_else(|| Error::Configuracion(format!("no existe el disparador «{}»", objeto.nombre))),
            TipoObjeto::Tipo => {
                let f = self
                    .textos(&format!(
                        "SELECT t.typtype, (SELECT json_agg(e.enumlabel ORDER BY e.enumsortorder) FROM pg_enum e WHERE e.enumtypid = t.oid), \
                         format_type(t.typbasetype, t.typtypmod), \
                         (SELECT json_agg(a.attname || ' ' || format_type(a.atttypid, a.atttypmod) ORDER BY a.attnum) FROM pg_attribute a \
                          WHERE a.attrelid = t.typrelid AND a.attnum > 0 AND NOT a.attisdropped), \
                         (SELECT string_agg(pg_get_constraintdef(c.oid), ' ') FROM pg_constraint c WHERE c.contypid = t.oid), t.typnotnull \
                         FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace WHERE n.nspname = {} AND t.typname = {}",
                        Self::lit(&esquema),
                        Self::lit(&objeto.nombre)
                    ))
                    .await?
                    .into_iter()
                    .next()
                    .ok_or_else(|| Error::Configuracion(format!("no existe el tipo «{}»", objeto.nombre)))?;
                Ok(match f.s(0).as_str() {
                    "e" => {
                        let v: Vec<String> = json_lista(&f.s(1)).iter().map(|x| d.literal_texto(x)).collect();
                        format!("CREATE TYPE {nombre} AS ENUM ({});\n", v.join(", "))
                    }
                    "d" => format!(
                        "CREATE DOMAIN {nombre} AS {}{}{};\n",
                        f.s(2),
                        if f.b(5) { " NOT NULL" } else { "" },
                        f.nv(4).map(|c| format!(" {c}")).unwrap_or_default()
                    ),
                    _ => format!("CREATE TYPE {nombre} AS (\n    {}\n);\n", json_lista(&f.s(3)).join(",\n    ")),
                })
            }
            TipoObjeto::Extension => Ok(format!(
                "CREATE EXTENSION IF NOT EXISTS {} WITH SCHEMA {};\n",
                d.citar_si_hace_falta(&objeto.nombre),
                d.citar_si_hace_falta(&esquema)
            )),
            otro => Err(Error::NoSoportado { motor: "PostgreSQL".into(), operacion: format!("DDL de {}", otro.plural().to_lowercase()) }),
        }
    }

    async fn catalogo(&mut self, ambito: &Ambito) -> Result<Catalogo> {
        // El catálogo es de una base: la pedida o, sin base, la del perfil
        // (la sesión de metadatos puede haberse quedado en otra al
        // desplegarla en el árbol).
        match ambito {
            Ambito::Base(b) | Ambito::Esquema { base: Some(b), .. } => self.asegurar_base(Some(b)).await?,
            _ => self.asegurar_base(None).await?,
        }
        let filtro = Self::filtro_esquema("n.nspname", ambito);
        let esquemas: Vec<String> = self
            .textos(&format!("SELECT n.nspname FROM pg_namespace n WHERE {} ORDER BY 1", Self::filtro_esquema("n.nspname", &Ambito::Servidor)))
            .await?
            .iter()
            .map(|f| f.s(0))
            .collect();
        let filas = self
            .textos(&format!(
                "SELECT n.nspname, c.relname, c.relkind, a.attname, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
                 EXISTS (SELECT 1 FROM pg_constraint p WHERE p.conrelid = c.oid AND p.contype = 'p' AND a.attnum = ANY (p.conkey)), \
                 col_description(c.oid, a.attnum), obj_description(c.oid, 'pg_class'), CASE WHEN c.reltuples >= 0 THEN c.reltuples::bigint END \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
                 WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND NOT c.relispartition AND {filtro} \
                 ORDER BY n.nspname, c.relname, a.attnum"
            ))
            .await?;
        let mut tablas: Vec<TablaCat> = Vec::new();
        for f in filas {
            let (e, n) = (f.s(0), f.s(1));
            if tablas.last().is_none_or(|t| t.tabla.esquema.as_deref() != Some(&e) || t.tabla.nombre != n) {
                tablas.push(TablaCat {
                    tabla: RefTabla::new(Some(&e), &n),
                    tipo: match f.s(2).as_str() {
                        "v" => TipoTablaCat::Vista,
                        "m" => TipoTablaCat::VistaMaterializada,
                        "f" => TipoTablaCat::TablaExterna,
                        _ => TipoTablaCat::Tabla,
                    },
                    columnas: vec![],
                    foraneas: vec![],
                    filas_aprox: f.u(9),
                    comentario: f.o(8),
                });
            }
            if let Some(t) = tablas.last_mut() {
                t.columnas.push(ColumnaCat { nombre: f.s(3), tipo: f.s(4), nulable: f.b(5), en_clave_primaria: f.b(6), comentario: f.o(7) });
            }
        }
        for fk in self.foraneas(&Self::filtro_esquema("sn.nspname", ambito)).await? {
            if let Some(t) = tablas.iter_mut().find(|t| t.tabla.esquema == fk.tabla.esquema && t.tabla.nombre == fk.tabla.nombre) {
                t.foraneas.push(ForaneaCat {
                    nombre: fk.nombre,
                    columnas: fk.columnas,
                    destino: RefTabla::new(fk.destino.esquema.as_deref(), &fk.destino.nombre),
                    columnas_destino: fk.columnas_destino,
                });
            }
        }
        let rutinas = self
            .textos(&format!(
                "SELECT n.nspname, p.proname, p.prokind = 'f', pg_get_function_arguments(p.oid) FROM pg_proc p \
                 JOIN pg_namespace n ON n.oid = p.pronamespace WHERE p.prokind IN ('f', 'p') AND {filtro} \
                 AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.objid = p.oid AND d.deptype = 'e') ORDER BY 1, 2"
            ))
            .await?
            .into_iter()
            .map(|f| dbcontroler_sql::catalogo::RutinaCat { esquema: f.o(0), nombre: f.s(1), es_funcion: f.b(2), firma: format!("({})", f.s(3)) })
            .collect();
        let info = self.info().await?;
        let defecto = match ambito {
            Ambito::Esquema { esquema, .. } => Some(esquema.clone()),
            _ => info.esquema_actual.clone(),
        };
        // search_path efectivo (sin pg_catalog ni los esquemas que no existen).
        let ruta_busqueda = self
            .textos("SELECT unnest(current_schemas(false))")
            .await
            .map(|v| v.iter().map(|f| f.s(0)).collect())
            .unwrap_or_default();
        Ok(Catalogo {
            dialecto: Dialecto::Postgres,
            base: info.base_actual,
            esquema_por_defecto: defecto,
            ruta_busqueda,
            esquemas,
            tablas,
            rutinas,
        })
    }

    async fn contar_filas(&mut self, objeto: &RefObjeto, control: &Control) -> Result<u64> {
        self.asegurar_base(objeto.base.as_deref()).await?;
        let sql = format!("SELECT count(*) FROM {}", objeto.ref_tabla().sql(Dialecto::Postgres));
        let cancelador = self.cancelador.clone();
        let r = {
            let consulta = self.conexion.fetch_one(sqlx::raw_sql(&sql));
            tokio::select! {
                r = consulta => Some(r),
                _ = control.cancelacion.esperar() => None,
            }
        };
        match r {
            Some(r) => {
                let f = r.map_err(|e| comun::error_de_sentencia(e).map(Error::Servidor).unwrap_or_else(|e| e))?;
                Ok(f.try_get_unchecked::<String, _>(0).ok().and_then(|t| t.parse().ok()).unwrap_or(0))
            }
            None => {
                let _ = cancelador.cancelar().await;
                self.recuperar().await;
                Err(Error::Cancelado)
            }
        }
    }

    async fn plan(&mut self, sql: &str, analizar: bool) -> Result<Plan> {
        let sql = sql.trim().trim_end_matches(';');
        let modifica = analizar && !crate::sentencias::es_lectura(crate::sentencias::clasificar(Dialecto::Postgres, sql));
        let opciones = if analizar { "FORMAT JSON, ANALYZE, BUFFERS" } else { "FORMAT JSON" };
        let propia = modifica && !self.en_transaccion;
        if modifica {
            self.simple(if propia { "BEGIN" } else { "SAVEPOINT dbcontroler_plan" }).await?;
        }
        let r = self.texto_unico(&format!("EXPLAIN ({opciones}) {sql}")).await;
        if modifica {
            let _ = self.simple(if propia { "ROLLBACK" } else { "ROLLBACK TO SAVEPOINT dbcontroler_plan" }).await;
        }
        let json = r?.ok_or_else(|| Error::Formato("EXPLAIN no devolvió nada".into()))?;
        crate::plan::desde_postgres_json(&json)
    }

    async fn aplicar(&mut self, lote: &LoteCambios) -> Result<ResultadoCambios> {
        // La tabla puede ser de otra base: el lote se aplica en esa base y
        // nunca en una tabla del mismo nombre de la base de la sesión.
        // Sin base, donde esté la sesión (la de la pestaña que editó el
        // resultado).
        if let Some(b) = lote.tabla.base.as_deref() {
            self.asegurar_base(Some(b)).await?;
        }
        comun::aplicar_lote(self, lote).await
    }

    async fn viva(&mut self) -> bool {
        matches!(tokio::time::timeout(Duration::from_secs(5), self.conexion.ping()).await, Ok(Ok(())))
    }

    async fn cerrar(mut self: Box<Self>) -> Result<()> {
        if self.en_transaccion {
            let _ = self.simple("ROLLBACK").await;
        }
        self.conexion.close().await.map_err(comun::error_sqlx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numeric(n: i16, peso: i16, signo: u16, escala: u16, d: &[i16]) -> Vec<u8> {
        let mut b = Vec::new();
        for x in [n, peso, signo as i16, escala as i16] {
            b.extend_from_slice(&x.to_be_bytes());
        }
        for x in d {
            b.extend_from_slice(&x.to_be_bytes());
        }
        b
    }

    #[test]
    fn numeric_en_binario() {
        // 12345.678 = [1, 2345, 6780] peso 1 escala 3
        assert_eq!(numeric_binario(&numeric(3, 1, 0, 3, &[1, 2345, 6780])).unwrap(), "12345.678");
        // -0.0012 = [12] peso -1 escala 4
        assert_eq!(numeric_binario(&numeric(1, -1, 0x4000, 4, &[12])).unwrap(), "-0.0012");
        // 10000000000000000000000000000000001 (sin límite de dígitos)
        let d = [10, 0, 0, 0, 0, 0, 0, 0, 1];
        assert_eq!(numeric_binario(&numeric(9, 8, 0, 0, &d)).unwrap(), format!("10{}1", "0".repeat(31)));
        assert_eq!(numeric_binario(&numeric(0, 0, 0, 2, &[])).unwrap(), "0.00");
        assert_eq!(numeric_binario(&numeric(0, 0, 0xC000, 0, &[])).unwrap(), "NaN");
        // 20000 = [2] peso 1 (el grupo de las unidades se omite)
        assert_eq!(numeric_binario(&numeric(1, 1, 0, 0, &[2])).unwrap(), "20000");
    }

    #[test]
    fn texto_de_postgres() {
        let v = desde_texto_pg("2026-11-30 10:20:30.5+01".into(), TipoLogico::FechaHoraZona, "timestamptz", 0);
        assert_eq!(v.mostrar(), "2026-11-30T10:20:30.500+01:00");
        let v = desde_texto_pg("{1,NULL,3}".into(), TipoLogico::Lista, "_int4", 0);
        assert_eq!(v, Valor::Lista(vec![Valor::Entero(1), Valor::Nulo, Valor::Entero(3)]));
        let v = desde_texto_pg("{\"a b\",c}".into(), TipoLogico::Lista, "text[]", 0);
        assert_eq!(v, Valor::Lista(vec![Valor::Texto("a b".into()), Valor::Texto("c".into())]));
        assert_eq!(desde_texto_pg("\\xcafe".into(), TipoLogico::Binario, "bytea", 0), Valor::Binario(vec![0xCA, 0xFE]));
        assert_eq!(desde_texto_pg("t".into(), TipoLogico::Booleano, "bool", 0), Valor::Booleano(true));
        assert!(matches!(desde_texto_pg("1 day 02:00:00".into(), TipoLogico::Intervalo, "interval", 0), Valor::Otro(_)));
        assert!(matches!(desde_texto_pg("infinity".into(), TipoLogico::Fecha, "date", 0), Valor::Otro(_)));
        assert_eq!(tipo_logico("_numeric"), TipoLogico::Lista);
        assert_eq!(tipo_logico("TIMESTAMPTZ"), TipoLogico::FechaHoraZona);
        assert_eq!(sin_parentesis("((precio > (0)::numeric))"), "precio > (0)::numeric");
        assert_eq!(sin_parentesis("(a > 0) AND (b < 1)"), "(a > 0) AND (b < 1)");
        let i = sqlx::postgres::types::PgInterval { months: 14, days: 3, microseconds: 3_723_000_000 };
        assert_eq!(texto_intervalo(&i), "1 year 2 mons 3 days 01:02:03");
    }
}
