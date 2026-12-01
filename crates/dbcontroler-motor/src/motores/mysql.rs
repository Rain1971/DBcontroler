//! MySQL y MariaDB con sqlx.
//!
//! * Conexión: `MySqlConnectOptions` (socket unix si `host` empieza por
//!   `/`), `ssl_mode` según el perfil y `charset utf8mb4`. Se desactivan
//!   los añadidos de sqlx al `sql_mode` (`PIPES_AS_CONCAT`) para que `||`
//!   signifique lo mismo que en el cliente del usuario. La zona de la sesión
//!   es UTC salvo que el perfil indique la opción `time_zone`. En el modo
//!   TLS «preferido», si el acuerdo TLS falla porque el servidor solo
//!   ofrece TLS antiguo, se repite una vez sin cifrar (`crate::tls`).
//! * MariaDB se reconoce por `SELECT VERSION()` (`…-MariaDB`); el motor y el
//!   dialecto pasan a MariaDB aunque el perfil diga MySQL.
//! * Varios conjuntos de resultados (`CALL`): `fetch_many` devuelve filas y
//!   resultados de sentencia intercalados.
//! * Sin parámetros se usa el protocolo de texto (los valores llegan como
//!   texto y se convierten aquí); con parámetros, el binario.
//! * Cancelar: `KILL QUERY <CONNECTION_ID()>` desde otra conexión.
//! * Introspección: `information_schema` (+ `TABLE_ROWS` aproximado y
//!   `DATA_LENGTH + INDEX_LENGTH`); DDL con `SHOW CREATE …`.
//! * Plan: `EXPLAIN FORMAT=JSON`; con «analizar», `EXPLAIN ANALYZE`
//!   (MySQL ≥ 8.0.18, árbol en texto) o `ANALYZE FORMAT=JSON` (MariaDB).
//!
//! Versiones mínimas: MySQL 5.7 y MariaDB 10.2 (columnas generadas,
//! `CHECK` desde MySQL 8.0.16).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use dbcontroler_sql::validacion::ClaseSentencia;
use dbcontroler_sql::{Catalogo, ColumnaCat, Dialecto, ForaneaCat, RefTabla, TablaCat, TipoTablaCat};
use futures::TryStreamExt;
use sqlx::mysql::{MySqlArguments, MySqlConnectOptions, MySqlRow, MySqlSslMode};
use sqlx::{Column, ConnectOptions, Connection, Executor, MySql, Row, TypeInfo, ValueRef};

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

/// Controlador de MySQL o MariaDB.
#[derive(Debug, Clone, Copy)]
pub struct ControladorMySql {
    /// `Motor::MySql` o `Motor::MariaDb` según el perfil (se corrige al
    /// conectar).
    pub motor: Motor,
}

/// Sesión MySQL o MariaDB.
pub struct SesionMySql {
    pub(crate) conexion: sqlx::MySqlConnection,
    pub(crate) motor: Motor,
    pub(crate) info: Option<InfoServidor>,
    pub(crate) en_transaccion: bool,
    pub(crate) autocommit: bool,
    pub(crate) cancelador: Arc<CanceladorMySql>,
    /// Desfase de la zona de la sesión respecto a UTC (en segundos), medido
    /// al conectar: con él se escriben los instantes con zona.
    pub(crate) desfase_s: i32,
    /// Va sin cifrar porque el servidor solo ofrece un TLS antiguo (reserva
    /// del modo «preferido»).
    pub(crate) cifrado_antiguo: bool,
}

/// Cancela con `KILL QUERY` desde una conexión nueva.
pub struct CanceladorMySql {
    opciones: MySqlConnectOptions,
    id: AtomicU64,
}

#[async_trait]
impl CanceladorServidor for CanceladorMySql {
    async fn cancelar(&self) -> Result<()> {
        let id = self.id.load(Ordering::SeqCst);
        let trabajo = async {
            let mut c = self.opciones.connect().await.map_err(comun::error_sqlx)?;
            c.execute(sqlx::raw_sql(&format!("KILL QUERY {id}"))).await.map_err(comun::error_sqlx)?;
            let _ = c.close().await;
            Ok(())
        };
        tokio::time::timeout(Duration::from_secs(10), trabajo).await.map_err(|_| Error::TiempoAgotado(10))?
    }
}

fn opciones(destino: &DestinoConexion) -> MySqlConnectOptions {
    let p = &destino.perfil;
    let mut o = MySqlConnectOptions::new()
        .username(if p.usuario.is_empty() { "root" } else { &p.usuario })
        .charset("utf8mb4")
        .pipes_as_concat(false)
        .no_engine_substitution(false);
    o = if destino.host.starts_with('/') { o.socket(&destino.host) } else { o.host(&destino.host) };
    if let Some(puerto) = destino.puerto {
        o = o.port(puerto);
    }
    if let Some(c) = &destino.contrasena {
        o = o.password(c.exponer());
    }
    if !p.base.is_empty() {
        o = o.database(&p.base);
    }
    // Sin `time_zone` en el perfil, la sesión usa la zona del servidor (sqlx
    // fijaría «+00:00» y NOW() o CURRENT_TIMESTAMP guardarían la hora UTC
    // en las columnas DATETIME).
    o = o.timezone(p.opciones.get("time_zone").cloned());
    o = o.ssl_mode(match p.tls.modo {
        ModoTls::Desactivado => MySqlSslMode::Disabled,
        ModoTls::Preferido => MySqlSslMode::Preferred,
        ModoTls::Requerido => MySqlSslMode::Required,
        ModoTls::VerificarCa => MySqlSslMode::VerifyCa,
        ModoTls::VerificarTodo => MySqlSslMode::VerifyIdentity,
    });
    if let Some(ca) = &p.tls.ca {
        o = o.ssl_ca(ca);
    }
    if let Some(c) = &p.tls.certificado {
        o = o.ssl_client_cert(c);
    }
    if let Some(k) = &p.tls.clave {
        o = o.ssl_client_key(k);
    }
    o.disable_statement_logging()
}

#[async_trait]
impl Controlador for ControladorMySql {
    fn motor(&self) -> Motor {
        self.motor
    }

    async fn conectar(&self, destino: &DestinoConexion) -> Result<Box<dyn Sesion>> {
        // En el modo «preferido», si el servidor solo ofrece un TLS que
        // rustls no admite, se repite una vez sin cifrar (ver `crate::tls`).
        let espera = destino.perfil.espera_conexion_s;
        let ((conexion, o), cifrado_antiguo) = tls::con_reserva(destino.perfil.tls.modo, |sin_tls| {
            let mut o = opciones(destino);
            if sin_tls {
                o = o.ssl_mode(MySqlSslMode::Disabled);
            }
            comun::con_espera(espera, async move {
                let c = o.connect().await.map_err(comun::error_sqlx)?;
                Ok((c, o))
            })
        })
        .await?;
        let cancelador = Arc::new(CanceladorMySql { opciones: o, id: AtomicU64::new(0) });
        let mut s = SesionMySql {
            conexion,
            motor: self.motor,
            info: None,
            en_transaccion: false,
            autocommit: destino.perfil.autocommit,
            cancelador,
            desfase_s: 0,
            cifrado_antiguo,
        };
        if let Ok(Some(d)) = s.texto_unico("SELECT TIME_TO_SEC(TIMEDIFF(NOW(), UTC_TIMESTAMP()))").await {
            s.desfase_s = d.trim().parse::<f64>().map(|x| x.round() as i32).unwrap_or(0);
        }
        if destino.perfil.solo_lectura {
            s.simple("SET SESSION TRANSACTION READ ONLY").await?;
        }
        for (k, v) in &destino.perfil.opciones {
            // Variables de sesión del perfil (`sql_mode`, `wait_timeout`…).
            if k != "time_zone" && crate::dbeaver::variable_de_sesion(k) {
                s.simple(&format!("SET SESSION {k} = {}", Dialecto::MySql.literal_texto(v))).await?;
            }
        }
        s.info().await?;
        Ok(Box::new(s))
    }
}

// ───────────────────────────── Tipos ─────────────────────────────

/// Tipo lógico por el nombre que da sqlx (`INT UNSIGNED`, `VARCHAR`…) o
/// por el `COLUMN_TYPE` de `information_schema` (`tinyint(1)`).
pub fn tipo_logico(nombre: &str) -> TipoLogico {
    let n = nombre.to_ascii_uppercase();
    if n.starts_with("TINYINT(1)") || n == "BOOLEAN" || n == "BOOL" {
        return TipoLogico::Booleano;
    }
    let base = n.split(['(', ' ']).next().unwrap_or("");
    match base {
        "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" | "INTEGER" | "BIGINT" | "YEAR" | "BIT" => TipoLogico::Entero,
        "FLOAT" | "DOUBLE" | "REAL" => TipoLogico::Real,
        "DECIMAL" | "NUMERIC" => TipoLogico::Decimal,
        "DATE" => TipoLogico::Fecha,
        "TIME" => TipoLogico::Hora,
        "DATETIME" => TipoLogico::FechaHora,
        // TIMESTAMP llega como la hora de pared de la zona de la sesión, igual
        // que la enseña cualquier cliente: se trata como fecha y hora sin zona
        // para no etiquetarla con un desfase que no es el suyo.
        "TIMESTAMP" => TipoLogico::FechaHora,
        "JSON" => TipoLogico::Json,
        "BINARY" | "VARBINARY" | "BLOB" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" => TipoLogico::Binario,
        "GEOMETRY" | "POINT" | "LINESTRING" | "POLYGON" | "MULTIPOINT" | "MULTILINESTRING" | "MULTIPOLYGON" | "GEOMETRYCOLLECTION" => {
            TipoLogico::Geometria
        }
        "UUID" => TipoLogico::Uuid,
        "INET4" | "INET6" => TipoLogico::Otro,
        _ => TipoLogico::Texto,
    }
}

fn columnas(fila: &MySqlRow) -> Vec<Columna> {
    fila.columns()
        .iter()
        .map(|c| {
            let nombre = c.type_info().name();
            Columna::simple(c.name(), nombre, tipo_logico(nombre))
        })
        .collect()
}

/// Fila en el protocolo de texto (sin parámetros).
fn fila_texto(r: &MySqlRow, cols: &[Columna], max: usize) -> Fila {
    (0..r.len()).map(|i| valor(r, i, cols.get(i), max, false)).collect()
}

/// Fila en el protocolo binario (con parámetros).
fn fila_binaria(r: &MySqlRow, cols: &[Columna], max: usize) -> Fila {
    (0..r.len()).map(|i| valor(r, i, cols.get(i), max, true)).collect()
}

/// Bytes que parecen texto (columnas con intercalación binaria, que el
/// protocolo marca como binarias).
fn bytes_o_texto(b: Vec<u8>, max: usize) -> Valor {
    match String::from_utf8(b) {
        Ok(t) if !t.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) => comun::texto(t, max),
        Ok(t) => comun::binario(t.into_bytes(), max),
        Err(e) => comun::binario(e.into_bytes(), max),
    }
}

fn valor(r: &MySqlRow, i: usize, col: Option<&Columna>, max: usize, binario: bool) -> Valor {
    let Ok(v) = r.try_get_raw(i) else { return Valor::Nulo };
    if v.is_null() {
        return Valor::Nulo;
    }
    let tipo = col.map(|c| c.tipo).unwrap_or(TipoLogico::Texto);
    let nombre = col.map(|c| c.tipo_servidor.as_str()).unwrap_or("");
    macro_rules! leer {
        ($t:ty) => {
            r.try_get_unchecked::<$t, _>(i).ok()
        };
    }
    if tipo == TipoLogico::Binario || tipo == TipoLogico::Geometria || nombre == "BIT" {
        let b = leer!(Vec<u8>).unwrap_or_default();
        return match (tipo, nombre) {
            (_, "BIT") => Valor::EnteroSinSigno(b.iter().fold(0u64, |a, x| (a << 8) | u64::from(*x))),
            // Entera: 4 bytes de SRID y el WKB (ver `edicion::literal`).
            (TipoLogico::Geometria, _) => comun::otro(nombre, format!("0x{}", crate::valor::hex(&b))),
            _ => bytes_o_texto(b, max),
        };
    }
    if binario {
        let v = match tipo {
            // TINYINT(1) también guarda códigos pequeños: solo 0 y 1 son lógicos.
            TipoLogico::Booleano => leer!(i64).map(booleano_o_entero),
            TipoLogico::Entero if nombre.ends_with("UNSIGNED") => leer!(u64).map(|n| match i64::try_from(n) {
                Ok(x) => Valor::Entero(x),
                Err(_) => Valor::EnteroSinSigno(n),
            }),
            TipoLogico::Entero => leer!(i64).map(Valor::Entero),
            TipoLogico::Real if nombre == "FLOAT" => leer!(f32).map(|x| Valor::Real(x.into())),
            TipoLogico::Real => leer!(f64).map(Valor::Real),
            TipoLogico::Fecha => leer!(chrono::NaiveDate).map(Valor::Fecha),
            TipoLogico::FechaHora => leer!(chrono::NaiveDateTime).map(Valor::FechaHora),
            TipoLogico::Hora => leer!(chrono::NaiveTime).map(Valor::Hora),
            TipoLogico::Json => leer!(serde_json::Value).map(Valor::json),
            _ => None,
        };
        if let Some(v) = v {
            return v;
        }
    }
    let t = match leer!(String) {
        Some(t) => t,
        None => return bytes_o_texto(leer!(Vec<u8>).unwrap_or_default(), max),
    };
    desde_texto_mysql(t, tipo, nombre, max)
}

/// Convierte el texto que manda MySQL (protocolo de texto).
pub(crate) fn desde_texto_mysql(t: String, tipo: TipoLogico, nombre: &str, max: usize) -> Valor {
    match tipo {
        TipoLogico::Booleano => t.parse::<i64>().map(booleano_o_entero).unwrap_or_else(|_| comun::otro(nombre, t)),
        TipoLogico::Entero => match t.parse::<i64>() {
            Ok(n) => Valor::Entero(n),
            Err(_) => t.parse::<u64>().map(Valor::EnteroSinSigno).unwrap_or_else(|_| comun::otro(nombre, t)),
        },
        TipoLogico::Real => t.parse().map(Valor::Real).unwrap_or_else(|_| comun::otro(nombre, t)),
        TipoLogico::Decimal => Valor::Decimal(t),
        TipoLogico::Fecha => crate::valor::leer_fecha(&t).map(Valor::Fecha).unwrap_or_else(|| comun::otro(nombre, t)),
        TipoLogico::Hora => crate::valor::leer_hora(&t).map(Valor::Hora).unwrap_or_else(|| comun::otro(nombre, t)),
        TipoLogico::FechaHora => crate::valor::leer_fecha_hora(&t).map(Valor::FechaHora).unwrap_or_else(|| comun::otro(nombre, t)),
        TipoLogico::Json if max == 0 || t.len() <= max => serde_json::from_str(&t).map(Valor::json).unwrap_or(Valor::Texto(t)),
        TipoLogico::Uuid => uuid::Uuid::parse_str(&t).map(Valor::Uuid).unwrap_or_else(|_| comun::otro(nombre, t)),
        TipoLogico::Otro => comun::otro(nombre, t),
        _ => comun::texto(t, max),
    }
}

fn booleano_o_entero(n: i64) -> Valor {
    if n == 0 || n == 1 { Valor::Booleano(n == 1) } else { Valor::Entero(n) }
}

type ConsultaMy<'q> = sqlx::query::Query<'q, MySql, MySqlArguments>;

/// Enlaza un valor como parámetro de MySQL.
///
/// Los instantes con zona se pasan a la hora de pared de la sesión
/// (`desfase_s`), que es como los interpreta el servidor.
fn enlazar<'q>(q: ConsultaMy<'q>, v: &Valor, desfase_s: i32) -> ConsultaMy<'q> {
    match v {
        Valor::Nulo => q.bind(None::<String>),
        Valor::Booleano(b) => q.bind(*b),
        Valor::Entero(n) => q.bind(*n),
        Valor::EnteroSinSigno(n) => q.bind(*n),
        Valor::Real(x) => q.bind(*x),
        Valor::Decimal(d) => q.bind(d.clone()),
        Valor::Texto(s) => q.bind(s.clone()),
        Valor::Binario(b) => q.bind(b.clone()),
        Valor::Fecha(d) => q.bind(*d),
        Valor::Hora(t) => q.bind(*t),
        Valor::FechaHora(t) => q.bind(*t),
        Valor::FechaHoraZona(t) => {
            let zona = chrono::FixedOffset::east_opt(desfase_s).unwrap_or(chrono::FixedOffset::east_opt(0).expect("cero"));
            q.bind(t.with_timezone(&zona).naive_local())
        }
        Valor::Uuid(u) => q.bind(u.to_string()),
        Valor::Json(j) => q.bind(j.to_string()),
        Valor::Lista(_) | Valor::Recortado(_) | Valor::Otro(_) => q.bind(v.mostrar()),
    }
}

// ───────────────────────────── Sesión ─────────────────────────────

impl SesionMySql {
    fn lit(t: &str) -> String {
        Dialecto::MySql.literal_texto(t)
    }

    fn d(&self) -> Dialecto {
        self.motor.dialecto()
    }

    fn mariadb(&self) -> bool {
        self.motor == Motor::MariaDb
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

    async fn base_actual(&mut self) -> Result<Option<String>> {
        self.texto_unico("SELECT DATABASE()").await
    }

    /// Filtro de bases («esquemas» en el árbol) para `information_schema`.
    async fn filtro(&mut self, columna: &str, ambito: &Ambito) -> Result<String> {
        Ok(match ambito {
            Ambito::Esquema { esquema, .. } | Ambito::Base(esquema) => format!("{columna} = {}", Self::lit(esquema)),
            Ambito::Servidor => {
                format!("{columna} NOT IN ('mysql', 'information_schema', 'performance_schema', 'sys')")
            }
        })
    }

    fn esquema_de(&self, o: &RefObjeto) -> Result<String> {
        o.esquema
            .clone()
            .or_else(|| o.base.clone())
            // La base actual de MySQL se guarda en `esquema_actual`.
            .or_else(|| self.info.as_ref().and_then(|i| i.esquema_actual.clone()))
            .ok_or_else(|| Error::Configuracion("no hay ninguna base de datos seleccionada".into()))
    }

    async fn foraneas(&mut self, filtro: &str) -> Result<Vec<ClaveForanea>> {
        let sql = format!(
            "SELECT k.CONSTRAINT_NAME, k.TABLE_SCHEMA, k.TABLE_NAME, k.COLUMN_NAME, k.REFERENCED_TABLE_SCHEMA, \
             k.REFERENCED_TABLE_NAME, k.REFERENCED_COLUMN_NAME, r.DELETE_RULE, r.UPDATE_RULE \
             FROM information_schema.KEY_COLUMN_USAGE k JOIN information_schema.REFERENTIAL_CONSTRAINTS r \
               ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND r.TABLE_NAME = k.TABLE_NAME \
             WHERE k.REFERENCED_TABLE_NAME IS NOT NULL AND {filtro} \
             ORDER BY k.TABLE_SCHEMA, k.TABLE_NAME, k.CONSTRAINT_NAME, k.ORDINAL_POSITION"
        );
        let mut r: Vec<ClaveForanea> = Vec::new();
        for f in self.textos(&sql).await? {
            let objeto = |e: String, n: String| RefObjeto { base: None, esquema: Some(e), nombre: n, tipo: TipoObjeto::Tabla };
            let nueva = !matches!(r.last(), Some(fk) if fk.nombre == f.o(0) && fk.tabla.esquema == f.o(1) && fk.tabla.nombre == f.s(2));
            if nueva {
                let regla = |x: String| (!matches!(x.as_str(), "NO ACTION" | "RESTRICT" | "")).then_some(x);
                r.push(ClaveForanea {
                    nombre: f.o(0),
                    tabla: objeto(f.s(1), f.s(2)),
                    columnas: vec![],
                    destino: objeto(f.s(4), f.s(5)),
                    columnas_destino: vec![],
                    al_borrar: regla(f.s(7)),
                    al_actualizar: regla(f.s(8)),
                });
            }
            let fk = r.last_mut().expect("recién añadida");
            fk.columnas.push(f.s(3));
            fk.columnas_destino.push(f.s(6));
        }
        Ok(r)
    }

    /// `SHOW CREATE …`: columna `n` de la primera fila.
    async fn show_create(&mut self, que: &str, nombre: &str, n: usize) -> Result<String> {
        let f = self.textos(&format!("SHOW CREATE {que} {nombre}")).await?;
        f.into_iter().next().and_then(|f| f.o(n)).ok_or_else(|| Error::Configuracion(format!("no existe {nombre}")))
    }
}

#[async_trait]
impl Basica for SesionMySql {
    fn dialecto_basico(&self) -> Dialecto {
        self.d()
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
        let fin = if parametros.is_empty() {
            let flujo = self.conexion.fetch_many(sqlx::raw_sql(sql));
            comun::consumir_sqlx(ej, flujo, |q| q.rows_affected(), columnas, fila_texto, Some(cancelador)).await?
        } else {
            let mut q = sqlx::query(sql);
            for p in parametros {
                q = enlazar(q, p, self.desfase_s);
            }
            let flujo = self.conexion.fetch_many(q);
            comun::consumir_sqlx(ej, flujo, |q| q.rows_affected(), columnas, fila_binaria, Some(cancelador)).await?
        };
        if matches!(fin, Fin::Cancelada | Fin::TiempoAgotado(_)) {
            self.recuperar().await;
        }
        if matches!(fin, Fin::Bien)
            && !ej.devolvio_conjuntos()
            && ej.clase() == ClaseSentencia::Lectura
            && crate::sentencias::primera_palabra(sql) == "SELECT"
            && let Ok(d) = (&mut self.conexion).describe(sql).await
        {
            let cols: Vec<Columna> = d.columns().iter().map(|c| Columna::simple(c.name(), c.type_info().name(), tipo_logico(c.type_info().name()))).collect();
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
            q = enlazar(q, p, self.desfase_s);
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
                        let f = fila_binaria(&r, &cols, 0);
                        filas.push(cols.into_iter().map(|c| c.nombre).zip(f.into_vec()).collect());
                    }
                }
                Err(e) => return Err(comun::error_de_sentencia(e).map(Error::Servidor).unwrap_or_else(|e| e)),
            }
        }
        // MariaDB no cuenta las filas afectadas cuando hay RETURNING.
        if devolver && afectadas == 0 {
            afectadas = filas.len() as u64;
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
            .map(|r| {
                FilaTexto(
                    (0..r.len())
                        .map(|i| {
                            r.try_get_unchecked::<Option<Vec<u8>>, _>(i).ok().flatten().map(|b| String::from_utf8_lossy(&b).into_owned())
                        })
                        .collect(),
                )
            })
            .collect())
    }

    async fn consultar_transaccion(&mut self) -> Result<bool> {
        if self.mariadb() {
            return Ok(self.texto_unico("SELECT @@in_transaction").await?.as_deref() == Some("1"));
        }
        // MySQL no lo expone en una variable, e INNODB_TRX no tiene fila
        // tras START TRANSACTION hasta que la transacción toca datos: no es
        // fiable. Quien llama deduce el estado por las palabras de la
        // sentencia (BEGIN, COMMIT, DDL con confirmación implícita…).
        Err(Error::NoSoportado { motor: "MySQL".into(), operacion: "consultar el estado de la transacción".into() })
    }
}

#[async_trait]
impl Sesion for SesionMySql {
    fn motor(&self) -> Motor {
        self.motor
    }

    async fn info(&mut self) -> Result<InfoServidor> {
        if let Some(i) = &self.info {
            return Ok(i.clone());
        }
        // `transaction_read_only` desde MySQL 5.7.20 y MariaDB 10.? (antes,
        // `tx_read_only`).
        let filas = match self
            .textos("SELECT VERSION(), CURRENT_USER(), DATABASE(), CONNECTION_ID(), @@session.time_zone, @@session.transaction_read_only")
            .await
        {
            Ok(f) => f,
            Err(_) => self.textos("SELECT VERSION(), CURRENT_USER(), DATABASE(), CONNECTION_ID(), @@session.time_zone, @@session.tx_read_only").await?,
        };
        let f = filas.into_iter().next().unwrap_or_default();
        let version_texto = f.s(0);
        if version_texto.to_ascii_lowercase().contains("mariadb") {
            self.motor = Motor::MariaDb;
        } else if self.motor == Motor::MariaDb {
            self.motor = Motor::MySql;
        }
        let mut partes = version_texto.split(['.', '-']).map(|p| p.parse::<u32>().unwrap_or(0));
        let version = (partes.next().unwrap_or(0), partes.next().unwrap_or(0));
        let id = f.u(3).unwrap_or(0);
        self.cancelador.id.store(id, Ordering::SeqCst);
        let cifrada = match self.textos("SHOW SESSION STATUS LIKE 'Ssl_cipher'").await {
            Ok(c) => c.first().map(|x| !x.s(1).is_empty()),
            Err(_) => None,
        };
        let i = InfoServidor {
            motor: self.motor,
            version_texto: format!("{} {version_texto}", self.motor.nombre()),
            version,
            usuario: f.s(1),
            base_actual: None,
            esquema_actual: f.o(2),
            id_sesion: Some(id.to_string()),
            zona_horaria: f.o(4),
            solo_lectura: f.b(5),
            cifrada,
            cifrado_antiguo: self.cifrado_antiguo,
        };
        self.info = Some(i.clone());
        Ok(i)
    }

    async fn usar(&mut self, ambito: &Ambito) -> Result<()> {
        let base = match ambito {
            Ambito::Servidor => return Ok(()),
            Ambito::Base(b) => b.clone(),
            Ambito::Esquema { esquema, .. } => esquema.clone(),
        };
        self.simple(&format!("USE {}", self.d().citar(&base))).await?;
        if let Some(i) = self.info.as_mut() {
            i.esquema_actual = Some(base);
        }
        Ok(())
    }

    async fn ejecutar(&mut self, peticion: &Peticion, salida: &Salida, control: &Control) -> Result<ResumenEjecucion> {
        let r = comun::ejecutar_script(self, peticion, salida, control).await;
        // `USE` en el script cambia la base actual (también `USE`otra`` o
        // `USE` con un salto de línea detrás: se busca la palabra sin más).
        if peticion.sql.to_ascii_uppercase().contains("USE")
            && let Ok(b) = self.base_actual().await
            && let Some(i) = self.info.as_mut()
        {
            i.esquema_actual = b;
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
                "SELECT s.SCHEMA_NAME, s.DEFAULT_CHARACTER_SET_NAME, s.DEFAULT_COLLATION_NAME, \
                 (SELECT SUM(t.DATA_LENGTH + t.INDEX_LENGTH) FROM information_schema.TABLES t WHERE t.TABLE_SCHEMA = s.SCHEMA_NAME), \
                 s.SCHEMA_NAME IN ('mysql', 'information_schema', 'performance_schema', 'sys') \
                 FROM information_schema.SCHEMATA s ORDER BY 5, 1",
            )
            .await?;
        Ok(filas
            .iter()
            .map(|f| BaseDatos {
                nombre: f.s(0),
                propietario: None,
                codificacion: f.o(1),
                intercalacion: f.o(2),
                tamano_bytes: f.u(3),
                es_sistema: f.b(4),
                accesible: true,
            })
            .collect())
    }

    async fn esquemas(&mut self, _base: Option<&str>) -> Result<Vec<Esquema>> {
        Ok(self
            .bases_de_datos()
            .await?
            .into_iter()
            .map(|b| Esquema { base: None, nombre: b.nombre, propietario: None, es_sistema: b.es_sistema, tamano_bytes: b.tamano_bytes })
            .collect())
    }

    async fn objetos(&mut self, ambito: &Ambito, tipos: &[TipoObjeto]) -> Result<Vec<ObjetoResumen>> {
        let quiere = |t: TipoObjeto| tipos.is_empty() || tipos.contains(&t);
        let mut r = Vec::new();
        let objeto = |e: String, n: String, t: TipoObjeto| RefObjeto { base: None, esquema: Some(e), nombre: n, tipo: t };
        let vacio = |o: RefObjeto| ObjetoResumen { objeto: o, comentario: None, filas_aprox: None, tamano_bytes: None, creado: None, modificado: None, tabla: None };
        if quiere(TipoObjeto::Tabla) || quiere(TipoObjeto::Vista) || quiere(TipoObjeto::Secuencia) {
            let filtro = self.filtro("TABLE_SCHEMA", ambito).await?;
            let sql = format!(
                "SELECT TABLE_TYPE, TABLE_SCHEMA, TABLE_NAME, TABLE_COMMENT, TABLE_ROWS, DATA_LENGTH + INDEX_LENGTH, CREATE_TIME, UPDATE_TIME \
                 FROM information_schema.TABLES WHERE {filtro} ORDER BY TABLE_SCHEMA, TABLE_NAME"
            );
            for f in self.textos(&sql).await? {
                let tipo = match f.s(0).as_str() {
                    "VIEW" | "SYSTEM VIEW" => TipoObjeto::Vista,
                    "SEQUENCE" => TipoObjeto::Secuencia,
                    _ => TipoObjeto::Tabla,
                };
                if !quiere(tipo) {
                    continue;
                }
                let es_tabla = tipo == TipoObjeto::Tabla;
                r.push(ObjetoResumen {
                    objeto: objeto(f.s(1), f.s(2), tipo),
                    comentario: f.nv(3).filter(|c| c != "VIEW"),
                    filas_aprox: if es_tabla { f.u(4) } else { None },
                    tamano_bytes: if es_tabla { f.u(5) } else { None },
                    creado: f.fecha(6),
                    modificado: f.fecha(7),
                    tabla: None,
                });
            }
        }
        if quiere(TipoObjeto::Procedimiento) || quiere(TipoObjeto::Funcion) {
            let filtro = self.filtro("ROUTINE_SCHEMA", ambito).await?;
            let sql = format!(
                "SELECT ROUTINE_TYPE, ROUTINE_SCHEMA, ROUTINE_NAME, ROUTINE_COMMENT, CREATED, LAST_ALTERED \
                 FROM information_schema.ROUTINES WHERE {filtro} ORDER BY ROUTINE_SCHEMA, ROUTINE_NAME"
            );
            for f in self.textos(&sql).await? {
                let tipo = if f.s(0) == "FUNCTION" { TipoObjeto::Funcion } else { TipoObjeto::Procedimiento };
                if !quiere(tipo) {
                    continue;
                }
                let mut x = vacio(objeto(f.s(1), f.s(2), tipo));
                x.comentario = f.nv(3);
                x.creado = f.fecha(4);
                x.modificado = f.fecha(5);
                r.push(x);
            }
        }
        if quiere(TipoObjeto::Disparador) {
            let filtro = self.filtro("TRIGGER_SCHEMA", ambito).await?;
            let sql = format!("SELECT TRIGGER_SCHEMA, TRIGGER_NAME, EVENT_OBJECT_TABLE, CREATED FROM information_schema.TRIGGERS WHERE {filtro} ORDER BY 1, 2");
            for f in self.textos(&sql).await? {
                let mut x = vacio(objeto(f.s(0), f.s(1), TipoObjeto::Disparador));
                x.tabla = f.o(2);
                x.creado = f.fecha(3);
                r.push(x);
            }
        }
        if quiere(TipoObjeto::Evento) {
            let filtro = self.filtro("EVENT_SCHEMA", ambito).await?;
            let sql = format!("SELECT EVENT_SCHEMA, EVENT_NAME, EVENT_COMMENT, CREATED, LAST_ALTERED FROM information_schema.EVENTS WHERE {filtro} ORDER BY 1, 2");
            for f in self.textos(&sql).await.unwrap_or_default() {
                let mut x = vacio(objeto(f.s(0), f.s(1), TipoObjeto::Evento));
                x.comentario = f.nv(2);
                x.creado = f.fecha(3);
                x.modificado = f.fecha(4);
                r.push(x);
            }
        }
        if quiere(TipoObjeto::Indice) {
            let filtro = self.filtro("TABLE_SCHEMA", ambito).await?;
            let sql = format!(
                "SELECT DISTINCT TABLE_SCHEMA, INDEX_NAME, TABLE_NAME FROM information_schema.STATISTICS WHERE {filtro} ORDER BY 1, 3, 2"
            );
            for f in self.textos(&sql).await? {
                let mut x = vacio(objeto(f.s(0), f.s(1), TipoObjeto::Indice));
                x.tabla = f.o(2);
                r.push(x);
            }
        }
        Ok(r)
    }

    async fn detalle_tabla(&mut self, objeto: &RefObjeto) -> Result<DetalleTabla> {
        let esquema = self.esquema_de(objeto)?;
        let (e, t) = (Self::lit(&esquema), Self::lit(&objeto.nombre));
        let resumen = self
            .textos(&format!(
                "SELECT TABLE_TYPE, TABLE_COMMENT, TABLE_ROWS, DATA_LENGTH + INDEX_LENGTH, CREATE_TIME, UPDATE_TIME, ENGINE, ROW_FORMAT, \
                 TABLE_COLLATION, AUTO_INCREMENT, CREATE_OPTIONS FROM information_schema.TABLES WHERE TABLE_SCHEMA = {e} AND TABLE_NAME = {t}"
            ))
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| Error::Configuracion(format!("no existe la tabla «{esquema}.{}»", objeto.nombre)))?;
        let es_vista = resumen.s(0).contains("VIEW");
        let filas = self
            .textos(&format!(
                "SELECT ORDINAL_POSITION, COLUMN_NAME, COLUMN_TYPE, DATA_TYPE, IS_NULLABLE, COLUMN_DEFAULT, EXTRA, COLUMN_COMMENT, \
                 COLLATION_NAME, CHARACTER_MAXIMUM_LENGTH, NUMERIC_PRECISION, NUMERIC_SCALE, GENERATION_EXPRESSION \
                 FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = {e} AND TABLE_NAME = {t} ORDER BY ORDINAL_POSITION"
            ))
            .await?;
        let mariadb = self.mariadb();
        let columnas = filas
            .iter()
            .map(|f| {
                let extra = f.s(6).to_ascii_lowercase();
                let generada = f.nv(12);
                let mut defecto = f.o(5);
                if mariadb && defecto.as_deref() == Some("NULL") {
                    defecto = None;
                }
                ColumnaTabla {
                    posicion: f.n(0).unwrap_or(0) as u32,
                    nombre: f.s(1),
                    tipo: tipo_logico(&f.s(2)),
                    tipo_servidor: f.s(2),
                    nulable: f.s(4) == "YES",
                    defecto: if generada.is_some() { None } else { defecto },
                    autoincremento: extra.contains("auto_increment"),
                    generada,
                    comentario: f.nv(7),
                    intercalacion: f.o(8),
                    longitud: f.n(9).and_then(|x| u32::try_from(x).ok()),
                    precision: f.n(10).and_then(|x| u8::try_from(x).ok()),
                    escala: f.n(11).and_then(|x| u8::try_from(x).ok()),
                }
            })
            .collect();
        let filas = self
            .textos(&format!(
                "SELECT INDEX_NAME, NON_UNIQUE, SEQ_IN_INDEX, COLUMN_NAME, COLLATION, INDEX_TYPE, SUB_PART \
                 FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = {e} AND TABLE_NAME = {t} \
                 ORDER BY INDEX_NAME = 'PRIMARY' DESC, INDEX_NAME, SEQ_IN_INDEX"
            ))
            .await?;
        let mut indices: Vec<Indice> = Vec::new();
        for f in &filas {
            let nombre = f.s(0);
            if indices.last().is_none_or(|i| i.nombre != nombre) {
                indices.push(Indice {
                    primario: nombre == "PRIMARY",
                    nombre,
                    columnas: vec![],
                    incluidas: vec![],
                    unico: f.s(1) == "0",
                    metodo: f.o(5),
                    condicion: None,
                    tamano_bytes: None,
                });
            }
            let mut expresion = f.o(3).unwrap_or_else(|| "(expresión)".into());
            if let Some(p) = f.nv(6) {
                expresion = format!("{expresion}({p})");
            }
            indices.last_mut().expect("recién añadido").columnas.push(ColumnaIndice { expresion, descendente: f.s(4) == "D" });
        }
        let clave_primaria = indices
            .iter()
            .find(|i| i.primario)
            .map(|i| ClavePrimaria { nombre: Some("PRIMARY".into()), columnas: i.columnas.iter().map(|c| c.expresion.clone()).collect() });
        let mut restricciones: Vec<Restriccion> = indices
            .iter()
            .filter(|i| i.unico && !i.primario)
            .map(|i| Restriccion {
                nombre: Some(i.nombre.clone()),
                tipo: TipoRestriccion::Unica,
                columnas: i.columnas.iter().map(|c| c.expresion.clone()).collect(),
                expresion: None,
            })
            .collect();
        // CHECK (MySQL ≥ 8.0.16, MariaDB ≥ 10.2).
        let checks = self
            .textos(&format!(
                "SELECT c.CONSTRAINT_NAME, c.CHECK_CLAUSE FROM information_schema.CHECK_CONSTRAINTS c \
                 JOIN information_schema.TABLE_CONSTRAINTS t ON t.CONSTRAINT_SCHEMA = c.CONSTRAINT_SCHEMA AND t.CONSTRAINT_NAME = c.CONSTRAINT_NAME \
                 WHERE t.CONSTRAINT_TYPE = 'CHECK' AND t.TABLE_SCHEMA = {e} AND t.TABLE_NAME = {t} ORDER BY 1"
            ))
            .await
            .unwrap_or_default();
        for f in checks {
            restricciones.push(Restriccion { nombre: f.o(0), tipo: TipoRestriccion::Comprobacion, columnas: vec![], expresion: f.o(1) });
        }
        let foraneas = self.foraneas(&format!("k.TABLE_SCHEMA = {e} AND k.TABLE_NAME = {t}")).await?;
        let referenciada_por = self.foraneas(&format!("k.REFERENCED_TABLE_SCHEMA = {e} AND k.REFERENCED_TABLE_NAME = {t}")).await?;
        let disparadores = self
            .textos(&format!(
                "SELECT TRIGGER_NAME, ACTION_TIMING, EVENT_MANIPULATION, ACTION_ORIENTATION, ACTION_STATEMENT \
                 FROM information_schema.TRIGGERS WHERE EVENT_OBJECT_SCHEMA = {e} AND EVENT_OBJECT_TABLE = {t} ORDER BY ACTION_ORDER"
            ))
            .await?
            .into_iter()
            .map(|f| Disparador {
                nombre: f.s(0),
                tabla: objeto.nombre.clone(),
                momento: f.s(1),
                eventos: vec![f.s(2)],
                por_fila: f.s(3) == "ROW",
                activo: true,
                definicion: f.o(4),
            })
            .collect();
        let definicion_vista = if es_vista {
            self.texto_unico(&format!("SELECT VIEW_DEFINITION FROM information_schema.VIEWS WHERE TABLE_SCHEMA = {e} AND TABLE_NAME = {t}")).await?
        } else {
            None
        };
        let mut opciones = Vec::new();
        for (k, i) in [("ENGINE", 6), ("ROW_FORMAT", 7), ("COLLATE", 8), ("AUTO_INCREMENT", 9)] {
            if let Some(v) = resumen.nv(i) {
                opciones.push((k.to_string(), v));
            }
        }
        if let Some(v) = resumen.nv(10) {
            opciones.push(("CREATE_OPTIONS".into(), v));
        }
        let tipo = if es_vista { TipoObjeto::Vista } else { TipoObjeto::Tabla };
        Ok(DetalleTabla {
            resumen: ObjetoResumen {
                objeto: RefObjeto { base: None, esquema: Some(esquema), nombre: objeto.nombre.clone(), tipo },
                comentario: resumen.nv(1).filter(|c| c != "VIEW"),
                filas_aprox: if es_vista { None } else { resumen.u(2) },
                tamano_bytes: if es_vista { None } else { resumen.u(3) },
                creado: resumen.fecha(4),
                modificado: resumen.fecha(5),
                tabla: None,
            },
            columnas,
            clave_primaria,
            foraneas,
            referenciada_por,
            indices,
            restricciones,
            disparadores,
            definicion_vista,
            opciones,
        })
    }

    async fn detalle_rutina(&mut self, objeto: &RefObjeto) -> Result<DetalleRutina> {
        let esquema = self.esquema_de(objeto)?;
        let (e, n) = (Self::lit(&esquema), Self::lit(&objeto.nombre));
        let f = self
            .textos(&format!(
                "SELECT ROUTINE_TYPE, DTD_IDENTIFIER, ROUTINE_BODY, IS_DETERMINISTIC, ROUTINE_COMMENT, SPECIFIC_NAME \
                 FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {e} AND ROUTINE_NAME = {n}"
            ))
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| Error::Configuracion(format!("no existe la rutina «{}»", objeto.nombre)))?;
        let es_funcion = f.s(0) == "FUNCTION";
        let parametros = self
            .textos(&format!(
                "SELECT PARAMETER_MODE, PARAMETER_NAME, DTD_IDENTIFIER FROM information_schema.PARAMETERS \
                 WHERE SPECIFIC_SCHEMA = {e} AND SPECIFIC_NAME = {} AND ORDINAL_POSITION > 0 ORDER BY ORDINAL_POSITION",
                Self::lit(&f.s(5))
            ))
            .await?
            .into_iter()
            .map(|p| ParametroRutina { nombre: p.nv(1), tipo: p.s(2), modo: p.nv(0).unwrap_or_else(|| "IN".into()), defecto: None })
            .collect();
        let nombre = self.d().calificado(Some(&esquema), &objeto.nombre);
        let definicion = self.show_create(if es_funcion { "FUNCTION" } else { "PROCEDURE" }, &nombre, 2).await.ok();
        Ok(DetalleRutina {
            objeto: RefObjeto {
                base: None,
                esquema: Some(esquema),
                nombre: objeto.nombre.clone(),
                tipo: if es_funcion { TipoObjeto::Funcion } else { TipoObjeto::Procedimiento },
            },
            parametros,
            retorno: if es_funcion { f.nv(1) } else { None },
            lenguaje: f.nv(2),
            determinista: Some(f.s(3) == "YES"),
            definicion,
            comentario: f.nv(4),
        })
    }

    async fn detalle_secuencia(&mut self, objeto: &RefObjeto) -> Result<DetalleSecuencia> {
        if !self.mariadb() {
            return Err(Error::NoSoportado { motor: self.motor.nombre().into(), operacion: "secuencias".into() });
        }
        let esquema = self.esquema_de(objeto)?;
        let nombre = self.d().calificado(Some(&esquema), &objeto.nombre);
        let f = self
            .textos(&format!("SELECT next_not_cached_value, minimum_value, maximum_value, start_value, increment, cycle_option FROM {nombre}"))
            .await?
            .into_iter()
            .next()
            .unwrap_or_default();
        Ok(DetalleSecuencia {
            objeto: objeto.clone(),
            tipo: None,
            ultimo: f.n(0),
            inicio: f.n(3).unwrap_or(1),
            incremento: f.n(4).unwrap_or(1),
            minimo: f.n(1),
            maximo: f.n(2),
            ciclica: f.b(5),
            propietaria: None,
        })
    }

    async fn ddl(&mut self, objeto: &RefObjeto) -> Result<String> {
        let esquema = self.esquema_de(objeto)?;
        let nombre = self.d().calificado(Some(&esquema), &objeto.nombre);
        let texto = match objeto.tipo {
            TipoObjeto::Tabla => {
                let mut s = self.show_create("TABLE", &nombre, 1).await?;
                s.push_str(";\n");
                let disparadores = self
                    .textos(&format!(
                        "SELECT TRIGGER_NAME FROM information_schema.TRIGGERS WHERE EVENT_OBJECT_SCHEMA = {} AND EVENT_OBJECT_TABLE = {} ORDER BY ACTION_ORDER",
                        Self::lit(&esquema),
                        Self::lit(&objeto.nombre)
                    ))
                    .await?;
                for f in disparadores {
                    let n = self.d().calificado(Some(&esquema), &f.s(0));
                    if let Ok(t) = self.show_create("TRIGGER", &n, 2).await {
                        s.push_str(&format!("\nDELIMITER //\n{t}//\nDELIMITER ;\n"));
                    }
                }
                return Ok(s);
            }
            TipoObjeto::Vista => self.show_create("VIEW", &nombre, 1).await?,
            TipoObjeto::Procedimiento => format!("DELIMITER //\n{}//\nDELIMITER ;", self.show_create("PROCEDURE", &nombre, 2).await?),
            TipoObjeto::Funcion => format!("DELIMITER //\n{}//\nDELIMITER ;", self.show_create("FUNCTION", &nombre, 2).await?),
            TipoObjeto::Disparador => format!("DELIMITER //\n{}//\nDELIMITER ;", self.show_create("TRIGGER", &nombre, 2).await?),
            TipoObjeto::Evento => format!("DELIMITER //\n{}//\nDELIMITER ;", self.show_create("EVENT", &nombre, 3).await?),
            TipoObjeto::Secuencia if self.mariadb() => self.show_create("SEQUENCE", &nombre, 1).await?,
            otro => return Err(Error::NoSoportado { motor: self.motor.nombre().into(), operacion: format!("DDL de {}", otro.plural().to_lowercase()) }),
        };
        Ok(if texto.ends_with(';') { format!("{texto}\n") } else { format!("{texto};\n") })
    }

    async fn catalogo(&mut self, ambito: &Ambito) -> Result<Catalogo> {
        let filtro = self.filtro("c.TABLE_SCHEMA", ambito).await?;
        let esquemas = self.esquemas(None).await?.into_iter().filter(|e| !e.es_sistema).map(|e| e.nombre).collect();
        let filas = self
            .textos(&format!(
                "SELECT c.TABLE_SCHEMA, c.TABLE_NAME, t.TABLE_TYPE, c.COLUMN_NAME, c.COLUMN_TYPE, c.IS_NULLABLE, c.COLUMN_KEY, \
                 c.COLUMN_COMMENT, t.TABLE_COMMENT, t.TABLE_ROWS FROM information_schema.COLUMNS c \
                 JOIN information_schema.TABLES t ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME \
                 WHERE {filtro} ORDER BY c.TABLE_SCHEMA, c.TABLE_NAME, c.ORDINAL_POSITION"
            ))
            .await?;
        let mut tablas: Vec<TablaCat> = Vec::new();
        for f in filas {
            let (e, n) = (f.s(0), f.s(1));
            if tablas.last().is_none_or(|t| t.tabla.esquema.as_deref() != Some(&e) || t.tabla.nombre != n) {
                let vista = f.s(2).contains("VIEW");
                tablas.push(TablaCat {
                    tabla: RefTabla::new(Some(&e), &n),
                    tipo: if vista { TipoTablaCat::Vista } else { TipoTablaCat::Tabla },
                    columnas: vec![],
                    foraneas: vec![],
                    filas_aprox: if vista { None } else { f.u(9) },
                    comentario: f.nv(8).filter(|c| c != "VIEW"),
                });
            }
            if let Some(t) = tablas.last_mut() {
                t.columnas.push(ColumnaCat { nombre: f.s(3), tipo: f.s(4), nulable: f.s(5) == "YES", en_clave_primaria: f.s(6) == "PRI", comentario: f.nv(7) });
            }
        }
        let filtro_fk = self.filtro("k.TABLE_SCHEMA", ambito).await?;
        for fk in self.foraneas(&filtro_fk).await? {
            if let Some(t) = tablas.iter_mut().find(|t| t.tabla.esquema == fk.tabla.esquema && t.tabla.nombre == fk.tabla.nombre) {
                t.foraneas.push(ForaneaCat {
                    nombre: fk.nombre,
                    columnas: fk.columnas,
                    destino: RefTabla::new(fk.destino.esquema.as_deref(), &fk.destino.nombre),
                    columnas_destino: fk.columnas_destino,
                });
            }
        }
        let filtro_r = self.filtro("r.ROUTINE_SCHEMA", ambito).await?;
        let rutinas = self
            .textos(&format!(
                "SELECT r.ROUTINE_SCHEMA, r.ROUTINE_NAME, r.ROUTINE_TYPE, \
                 (SELECT GROUP_CONCAT(CONCAT_WS(' ', p.PARAMETER_NAME, p.DTD_IDENTIFIER) ORDER BY p.ORDINAL_POSITION SEPARATOR ', ') \
                  FROM information_schema.PARAMETERS p WHERE p.SPECIFIC_SCHEMA = r.ROUTINE_SCHEMA AND p.SPECIFIC_NAME = r.SPECIFIC_NAME AND p.ORDINAL_POSITION > 0) \
                 FROM information_schema.ROUTINES r WHERE {filtro_r} ORDER BY 1, 2"
            ))
            .await?
            .into_iter()
            .map(|f| dbcontroler_sql::catalogo::RutinaCat { esquema: f.o(0), nombre: f.s(1), es_funcion: f.s(2) == "FUNCTION", firma: format!("({})", f.s(3)) })
            .collect();
        let defecto = match ambito {
            Ambito::Esquema { esquema, .. } | Ambito::Base(esquema) => Some(esquema.clone()),
            Ambito::Servidor => self.base_actual().await?,
        };
        // En MySQL la base es el esquema: el catálogo es «de» la base por
        // defecto, que es también donde se busca un nombre sin calificar.
        Ok(Catalogo {
            dialecto: self.d(),
            base: defecto.clone(),
            ruta_busqueda: defecto.iter().cloned().collect(),
            esquema_por_defecto: defecto,
            esquemas,
            tablas,
            rutinas,
        })
    }

    async fn contar_filas(&mut self, objeto: &RefObjeto, control: &Control) -> Result<u64> {
        let esquema = self.esquema_de(objeto)?;
        let sql = format!("SELECT COUNT(*) FROM {}", self.d().calificado(Some(&esquema), &objeto.nombre));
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
        if !analizar {
            let json = self.texto_unico(&format!("EXPLAIN FORMAT=JSON {sql}")).await?.ok_or_else(|| Error::Formato("EXPLAIN no devolvió nada".into()))?;
            return crate::plan::desde_mysql_json(&json);
        }
        let modifica = !crate::sentencias::es_lectura(crate::sentencias::clasificar(self.d(), sql));
        let propia = modifica && !self.en_transaccion;
        if modifica {
            self.simple(if propia { "START TRANSACTION" } else { "SAVEPOINT dbcontroler_plan" }).await?;
        }
        let r = if self.mariadb() {
            match self.texto_unico(&format!("ANALYZE FORMAT=JSON {sql}")).await {
                Ok(Some(j)) => crate::plan::desde_mysql_json(&j),
                Ok(None) => Err(Error::Formato("ANALYZE no devolvió nada".into())),
                Err(e) => Err(e),
            }
        } else {
            match self.texto_unico(&format!("EXPLAIN ANALYZE {sql}")).await {
                Ok(Some(t)) => crate::plan::desde_mysql_arbol(&t),
                Ok(None) => Err(Error::Formato("EXPLAIN ANALYZE no devolvió nada".into())),
                Err(e) => Err(e),
            }
        };
        if modifica {
            let _ = self.simple(if propia { "ROLLBACK" } else { "ROLLBACK TO SAVEPOINT dbcontroler_plan" }).await;
        }
        r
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
        self.conexion.close().await.map_err(comun::error_sqlx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tipos_y_textos() {
        assert_eq!(tipo_logico("tinyint(1)"), TipoLogico::Booleano);
        assert_eq!(tipo_logico("BIGINT UNSIGNED"), TipoLogico::Entero);
        assert_eq!(tipo_logico("varchar(80)"), TipoLogico::Texto);
        assert_eq!(tipo_logico("decimal(10,2)"), TipoLogico::Decimal);
        assert_eq!(tipo_logico("TIMESTAMP"), TipoLogico::FechaHora);
        assert_eq!(tipo_logico("VARBINARY"), TipoLogico::Binario);
        assert_eq!(desde_texto_mysql("18446744073709551615".into(), TipoLogico::Entero, "BIGINT UNSIGNED", 0), Valor::EnteroSinSigno(u64::MAX));
        assert_eq!(desde_texto_mysql("12345678901234567890.123".into(), TipoLogico::Decimal, "DECIMAL", 0), Valor::Decimal("12345678901234567890.123".into()));
        // TIMESTAMP: la hora de pared de la sesión, sin inventar una zona.
        assert_eq!(desde_texto_mysql("2026-11-30 10:00:00".into(), TipoLogico::FechaHora, "TIMESTAMP", 0).mostrar(), "2026-11-30 10:00:00");
        // TINYINT(1) con códigos distintos de 0 y 1 no pierde el valor.
        assert_eq!(desde_texto_mysql("5".into(), TipoLogico::Booleano, "TINYINT(1)", 0), Valor::Entero(5));
        assert_eq!(desde_texto_mysql("1".into(), TipoLogico::Booleano, "TINYINT(1)", 0), Valor::Booleano(true));
        assert!(matches!(desde_texto_mysql("838:59:59".into(), TipoLogico::Hora, "TIME", 0), Valor::Otro(_)));
        assert!(matches!(desde_texto_mysql("0000-00-00".into(), TipoLogico::Fecha, "DATE", 0), Valor::Otro(_)));
        assert_eq!(bytes_o_texto(b"hola".to_vec(), 0), Valor::Texto("hola".into()));
        assert_eq!(bytes_o_texto(vec![0, 159, 146], 0), Valor::Binario(vec![0, 159, 146]));
    }
}
