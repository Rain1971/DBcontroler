//! SQL Server con tiberius (TDS 7.3+, TLS con rustls).
//!
//! * Conexión: `tiberius::Config` con servidor y puerto, o instancia con
//!   nombre (SQL Browser por UDP), usuario y contraseña de SQL Server,
//!   cifrado según el perfil (`trust_cert()` si no se verifica) y
//!   `ApplicationIntent=ReadOnly` en las conexiones de solo lectura. El
//!   flujo TCP de tokio se adapta con `tokio_util::compat`. Si el servidor
//!   redirige (Azure), se sigue la redirección.
//! * TLS: en TDS el inicio de sesión va cifrado incluso con «Sin cifrar»
//!   (`EncryptionLevel::Off`), así que con un servidor que solo ofrece TLS
//!   antiguo no hay reserva sin cifrar como en MySQL y PostgreSQL: la única
//!   forma sería declarar que el cliente no admite cifrado
//!   (`ENCRYPT_NOT_SUP`), y entonces la contraseña viajaría casi en claro.
//!   El fallo se informa con `Error::NegociacionTls`.
//! * Sin parámetros, cada lote va con `simple_query` (lote TDS: conserva
//!   `USE`, `SET` y las tablas `#temporales`); con parámetros, con
//!   `sp_executesql`. Varios conjuntos: `QueryItem::Metadata` abre cada uno
//!   (también los vacíos, así que siempre hay cabecera).
//! * Filas afectadas de un lote: `SELECT @@ROWCOUNT` después.
//! * Mensajes `PRINT`: tiberius 0.13 no los entrega (solo a su registro).
//! * Cancelar: tiberius no expone el paquete `attention`; se manda
//!   `KILL <spid>` desde otra conexión y la sesión se vuelve a abrir (con la
//!   misma base). Una transacción abierta se pierde y se avisa.
//! * Introspección: `sys.*` (`sys.objects`, `sys.columns`, `sys.indexes`,
//!   `sys.foreign_keys`, `sys.partitions` para filas aproximadas,
//!   `sys.allocation_units` para tamaños); DDL reconstruido y
//!   `OBJECT_DEFINITION` para vistas, rutinas y disparadores.
//! * Plan: `SET SHOWPLAN_XML ON` (estimado) o `SET STATISTICS XML ON`
//!   (real, dentro de una transacción que se deshace si modifica).
//! * `GO` separa lotes (lo hace `dividir_sentencias`).
//!
//! Versión mínima: SQL Server 2012 (`sys.sequences`, `OFFSET … FETCH`).

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use dbcontroler_sql::errores::ErrorServidor;
use dbcontroler_sql::validacion::ClaseSentencia;
use dbcontroler_sql::{Catalogo, ColumnaCat, Dialecto, ForaneaCat, RefTabla, TablaCat, TipoTablaCat};
use futures::TryStreamExt;
use tiberius::{AuthMethod, Client, ColumnData, ColumnType, Config, EncryptionLevel, FromSql, QueryItem};
use tokio_util::compat::TokioAsyncWriteCompatExt;

use super::comun::{self, Basica, Ejecutor, Fin, FilaTexto, Paso};
use crate::controlador::{CanceladorServidor, Controlador, DestinoConexion, Sesion};
use crate::edicion::{ColumnaValor, LoteCambios, ResultadoCambios};
use crate::ejecucion::{Aislamiento, Control, NivelMensaje, Peticion, ResumenEjecucion, Salida};
use crate::introspeccion::{
    Ambito, BaseDatos, ClaveForanea, ClavePrimaria, ColumnaIndice, ColumnaTabla, DetalleRutina, DetalleSecuencia,
    DetalleTabla, Disparador, Esquema, Indice, InfoServidor, ObjetoResumen, ParametroRutina, RefObjeto, Restriccion,
    TipoObjeto, TipoRestriccion,
};
use crate::perfil::ModoTls;
use crate::plan::Plan;
use crate::valor::{Columna, Fila, Motor, TipoLogico, Valor};
use crate::{Error, Result};

/// Flujo TCP de tokio adaptado a los traits de `futures` que usa tiberius.
pub type FlujoTds = tokio_util::compat::Compat<tokio::net::TcpStream>;

/// Controlador de SQL Server.
#[derive(Debug, Clone, Copy)]
pub struct ControladorSqlServer;

/// Sesión SQL Server.
pub struct SesionSqlServer {
    pub(crate) cliente: tiberius::Client<FlujoTds>,
    pub(crate) info: Option<InfoServidor>,
    pub(crate) en_transaccion: bool,
    pub(crate) destino: DestinoConexion,
    pub(crate) cancelador: Arc<CanceladorSqlServer>,
}

/// Manda `KILL <spid>` desde otra conexión.
pub struct CanceladorSqlServer {
    destino: DestinoConexion,
    spid: AtomicI64,
}

#[async_trait]
impl CanceladorServidor for CanceladorSqlServer {
    async fn cancelar(&self) -> Result<()> {
        let spid = self.spid.load(Ordering::SeqCst);
        if spid <= 0 {
            return Ok(());
        }
        let trabajo = async {
            let mut c = conectar_tds(&self.destino, None).await?;
            c.simple_query(format!("KILL {spid}")).await.map_err(error_tds)?.into_results().await.map_err(error_tds)?;
            let _ = c.close().await;
            Ok(())
        };
        tokio::time::timeout(Duration::from_secs(10), trabajo).await.map_err(|_| Error::TiempoAgotado(10))?
    }
}

/// Configuración de tiberius a partir del destino.
pub(crate) fn configuracion(destino: &DestinoConexion, base: Option<&str>) -> Config {
    let p = &destino.perfil;
    let mut c = Config::new();
    c.host(&destino.host);
    if let Some(puerto) = destino.puerto {
        c.port(puerto);
    }
    if let Some(i) = p.instancia.as_deref().filter(|i| !i.is_empty()) {
        c.instance_name(i);
    }
    let base = base.map(str::to_string).unwrap_or_else(|| p.base.clone());
    if !base.is_empty() {
        c.database(base);
    }
    c.application_name(&destino.nombre_aplicacion);
    let clave = destino.contrasena.as_ref().map(|s| s.exponer().to_string()).unwrap_or_default();
    c.authentication(AuthMethod::sql_server(&p.usuario, clave));
    match p.tls.modo {
        // Solo se cifra el inicio de sesión (la contraseña nunca va en claro).
        ModoTls::Desactivado => c.encryption(EncryptionLevel::Off),
        ModoTls::Preferido => {
            c.encryption(EncryptionLevel::On);
            c.trust_cert();
        }
        ModoTls::Requerido => {
            c.encryption(EncryptionLevel::Required);
            c.trust_cert();
        }
        // «Verificar» manda: la opción TrustServerCertificate (que puede
        // llegar importada de DBeaver) no desactiva la verificación.
        ModoTls::VerificarCa | ModoTls::VerificarTodo => {
            c.encryption(EncryptionLevel::Required);
            if let Some(ca) = &p.tls.ca {
                c.trust_cert_ca(ca.display().to_string());
            }
        }
    }
    if p.solo_lectura {
        c.readonly(true);
    }
    c
}

/// Abre un cliente TDS (sigue la redirección si el servidor la pide).
pub(crate) async fn conectar_tds(destino: &DestinoConexion, base: Option<&str>) -> Result<Client<FlujoTds>> {
    let mut config = configuracion(destino, base);
    for _ in 0..2 {
        let tcp = if destino.perfil.instancia.as_deref().is_some_and(|i| !i.is_empty()) {
            use tiberius::SqlBrowser;
            tokio::net::TcpStream::connect_named(&config).await.map_err(error_tds)?
        } else {
            tokio::net::TcpStream::connect(config.get_addr()).await.map_err(crate::tls::error_io)?
        };
        tcp.set_nodelay(true).ok();
        match Client::connect(config.clone(), tcp.compat_write()).await {
            Ok(c) => return Ok(c),
            Err(tiberius::error::Error::Routing { host, port }) => {
                config.host(host);
                config.port(port);
            }
            Err(e) => return Err(error_tds(e)),
        }
    }
    Err(Error::Conexion("el servidor redirige la conexión en bucle".into()))
}

/// Error de tiberius a error del motor.
pub(crate) fn error_tds(e: tiberius::error::Error) -> Error {
    use std::io::ErrorKind as IoErrorKind;
    use tiberius::error::Error as E;
    match e {
        E::Server(t) if t.code() == 18456 => Error::Autenticacion(t.message().to_string()),
        E::Server(t) => Error::Servidor(error_servidor(&t)),
        // tiberius solo conserva el texto del error de rustls.
        E::Io { kind: IoErrorKind::InvalidData, message } | E::Tls(message) if crate::tls::texto_es_negociacion(&message) => {
            Error::NegociacionTls { detalle: message, inicio_siempre_cifrado: true }
        }
        E::Io { kind, message } => crate::tls::error_io(std::io::Error::new(kind, message)),
        E::Tls(m) => Error::Tls(m),
        E::Routing { host, port } => Error::Conexion(format!("el servidor redirige a {host}:{port}")),
        otro => Error::Interno(otro.to_string()),
    }
}

fn error_servidor(t: &tiberius::error::TokenError) -> ErrorServidor {
    ErrorServidor {
        sqlstate: None,
        codigo: Some(i64::from(t.code())),
        mensaje: t.message().to_string(),
        posicion: None,
        detalle: (t.line() > 0).then(|| format!("línea {} del lote{}", t.line(), if t.procedure().is_empty() { String::new() } else { format!(", en {}", t.procedure()) })),
        pista: None,
    }
}

/// Error de una sentencia: los del servidor se informan en su resumen; el
/// resto (red) cortan la ejecución.
fn error_de_sentencia(e: tiberius::error::Error) -> Result<ErrorServidor> {
    match e {
        tiberius::error::Error::Server(t) => Ok(error_servidor(&t)),
        tiberius::error::Error::Conversion(m) | tiberius::error::Error::Encoding(m) => {
            Ok(ErrorServidor { mensaje: format!("no se pudo convertir un valor: {m}"), ..Default::default() })
        }
        otro => Err(error_tds(otro)),
    }
}

#[async_trait]
impl Controlador for ControladorSqlServer {
    fn motor(&self) -> Motor {
        Motor::SqlServer
    }

    async fn conectar(&self, destino: &DestinoConexion) -> Result<Box<dyn Sesion>> {
        let cliente = comun::con_espera(destino.perfil.espera_conexion_s, conectar_tds(destino, None)).await?;
        let cancelador = Arc::new(CanceladorSqlServer { destino: destino.clone(), spid: AtomicI64::new(0) });
        let mut s = SesionSqlServer { cliente, info: None, en_transaccion: false, destino: destino.clone(), cancelador };
        s.info().await?;
        Ok(Box::new(s))
    }
}

// ───────────────────────────── Tipos ─────────────────────────────

/// Nombre SQL y tipo lógico de un tipo de columna de TDS.
pub fn tipo_columna(t: ColumnType) -> (&'static str, TipoLogico) {
    use ColumnType as C;
    match t {
        C::Null => ("null", TipoLogico::Otro),
        C::Bit | C::Bitn => ("bit", TipoLogico::Booleano),
        C::Int1 => ("tinyint", TipoLogico::Entero),
        C::Int2 => ("smallint", TipoLogico::Entero),
        C::Int4 | C::Intn => ("int", TipoLogico::Entero),
        C::Int8 => ("bigint", TipoLogico::Entero),
        C::Float4 => ("real", TipoLogico::Real),
        C::Float8 | C::Floatn => ("float", TipoLogico::Real),
        C::Money | C::Money4 => ("money", TipoLogico::Decimal),
        C::Decimaln => ("decimal", TipoLogico::Decimal),
        C::Numericn => ("numeric", TipoLogico::Decimal),
        C::Datetime | C::Datetimen => ("datetime", TipoLogico::FechaHora),
        C::Datetime4 => ("smalldatetime", TipoLogico::FechaHora),
        C::Datetime2 => ("datetime2", TipoLogico::FechaHora),
        C::Daten => ("date", TipoLogico::Fecha),
        C::Timen => ("time", TipoLogico::Hora),
        C::DatetimeOffsetn => ("datetimeoffset", TipoLogico::FechaHoraZona),
        C::Guid => ("uniqueidentifier", TipoLogico::Uuid),
        C::BigVarBin => ("varbinary", TipoLogico::Binario),
        C::BigBinary => ("binary", TipoLogico::Binario),
        C::Image => ("image", TipoLogico::Binario),
        C::BigVarChar => ("varchar", TipoLogico::Texto),
        C::BigChar => ("char", TipoLogico::Texto),
        C::NVarchar => ("nvarchar", TipoLogico::Texto),
        C::NChar => ("nchar", TipoLogico::Texto),
        C::Text => ("text", TipoLogico::Texto),
        C::NText => ("ntext", TipoLogico::Texto),
        C::Xml => ("xml", TipoLogico::Xml),
        C::Udt => ("udt", TipoLogico::Otro),
        C::SSVariant => ("sql_variant", TipoLogico::Otro),
    }
}

/// Tipo lógico por el nombre (`sys.types`).
pub fn tipo_logico(nombre: &str) -> TipoLogico {
    match nombre.to_ascii_lowercase().as_str() {
        "bit" => TipoLogico::Booleano,
        "tinyint" | "smallint" | "int" | "bigint" => TipoLogico::Entero,
        "real" | "float" => TipoLogico::Real,
        "decimal" | "numeric" | "money" | "smallmoney" => TipoLogico::Decimal,
        "date" => TipoLogico::Fecha,
        "time" => TipoLogico::Hora,
        "datetime" | "datetime2" | "smalldatetime" => TipoLogico::FechaHora,
        "datetimeoffset" => TipoLogico::FechaHoraZona,
        "uniqueidentifier" => TipoLogico::Uuid,
        "binary" | "varbinary" | "image" | "timestamp" | "rowversion" => TipoLogico::Binario,
        "char" | "varchar" | "nchar" | "nvarchar" | "text" | "ntext" | "sysname" => TipoLogico::Texto,
        "xml" => TipoLogico::Xml,
        "geography" | "geometry" => TipoLogico::Geometria,
        _ => TipoLogico::Otro,
    }
}

/// Tipo completo como se escribe en un CREATE TABLE.
pub fn tipo_completo(nombre: &str, max_length: i64, precision: i64, escala: i64) -> String {
    let n = nombre.to_ascii_lowercase();
    match n.as_str() {
        "varchar" | "char" | "varbinary" | "binary" => {
            if max_length < 0 { format!("{n}(max)") } else { format!("{n}({max_length})") }
        }
        "nvarchar" | "nchar" => {
            if max_length < 0 { format!("{n}(max)") } else { format!("{n}({})", max_length / 2) }
        }
        "decimal" | "numeric" => format!("{n}({precision},{escala})"),
        "datetime2" | "time" | "datetimeoffset" if escala != 7 => format!("{n}({escala})"),
        "float" if precision != 53 => format!("{n}({precision})"),
        _ => n,
    }
}

/// Texto exacto de un `Numeric` de tiberius.
pub fn numeric_texto(n: tiberius::numeric::Numeric) -> String {
    let v = n.value();
    let escala = n.scale() as usize;
    let negativo = v < 0;
    let mut d = v.unsigned_abs().to_string();
    if escala > 0 {
        if d.len() <= escala {
            d = format!("{}{d}", "0".repeat(escala - d.len() + 1));
        }
        d.insert(d.len() - escala, '.');
    }
    if negativo { format!("-{d}") } else { d }
}

/// Valor de una celda de tiberius.
pub fn valor_tds(d: &ColumnData<'static>, max: usize) -> Valor {
    use ColumnData as D;
    match d {
        D::U8(Some(x)) => Valor::Entero((*x).into()),
        D::I16(Some(x)) => Valor::Entero((*x).into()),
        D::I32(Some(x)) => Valor::Entero((*x).into()),
        D::I64(Some(x)) => Valor::Entero(*x),
        D::F32(Some(x)) => Valor::Real((*x).into()),
        D::F64(Some(x)) => Valor::Real(*x),
        D::Bit(Some(b)) => Valor::Booleano(*b),
        D::String(Some(s)) => comun::texto(s.to_string(), max),
        D::Guid(Some(u)) => Valor::Uuid(*u),
        D::Binary(Some(b)) => comun::binario(b.to_vec(), max),
        D::Numeric(Some(n)) => Valor::Decimal(numeric_texto(*n)),
        D::Xml(Some(x)) => comun::texto(x.to_string(), max),
        D::DateTime(Some(_)) | D::SmallDateTime(Some(_)) | D::DateTime2(Some(_)) => {
            chrono::NaiveDateTime::from_sql(d).ok().flatten().map(Valor::FechaHora).unwrap_or(Valor::Nulo)
        }
        D::Date(Some(_)) => chrono::NaiveDate::from_sql(d).ok().flatten().map(Valor::Fecha).unwrap_or(Valor::Nulo),
        D::Time(Some(_)) => chrono::NaiveTime::from_sql(d).ok().flatten().map(Valor::Hora).unwrap_or(Valor::Nulo),
        D::DateTimeOffset(Some(_)) => {
            chrono::DateTime::<chrono::FixedOffset>::from_sql(d).ok().flatten().map(Valor::FechaHoraZona).unwrap_or(Valor::Nulo)
        }
        _ => Valor::Nulo,
    }
}

/// `money` y `smallmoney`: tiberius los entrega como `f64` (el entero
/// escalado dividido entre 10 000). Se vuelve al decimal de 4 cifras, que
/// es exacto mientras el entero escalado quepa en un `f64` (importes de
/// hasta unos 900 000 millones).
pub fn dinero_tds(d: &ColumnData<'static>) -> Valor {
    match d {
        ColumnData::F64(Some(x)) if x.is_finite() => {
            let t = format!("{x:.4}");
            Valor::Decimal(if t.starts_with("-0.0000") { t[1..].to_string() } else { t })
        }
        otro => valor_tds(otro, 0),
    }
}

/// La sentencia con NOCOUNT y su recuento propio al final.
fn con_recuento(sql: &str) -> String {
    format!("SET NOCOUNT ON; {}; SELECT @@ROWCOUNT AS filas", sql.trim().trim_end_matches(';'))
}

/// Texto de una celda (introspección).
fn texto_tds(d: &ColumnData<'static>) -> Option<String> {
    match valor_tds(d, 0) {
        Valor::Nulo => None,
        Valor::Booleano(b) => Some(if b { "1" } else { "0" }.into()),
        Valor::Binario(b) => Some(String::from_utf8_lossy(&b).into_owned()),
        v => Some(v.mostrar()),
    }
}

fn columnas_tds(cols: &[tiberius::Column]) -> Vec<Columna> {
    cols.iter()
        .map(|c| {
            let (nombre, tipo) = tipo_columna(c.column_type());
            Columna::simple(c.name(), nombre, tipo)
        })
        .collect()
}

/// Decimal en texto a `Numeric` (si cabe en 38 dígitos).
fn numeric_de(t: &str) -> Option<tiberius::numeric::Numeric> {
    let (ent, frac) = t.split_once('.').unwrap_or((t, ""));
    if ent.trim_start_matches('-').len() + frac.len() > 38 || frac.len() > 37 {
        return None;
    }
    let v: i128 = format!("{ent}{frac}").parse().ok()?;
    Some(tiberius::numeric::Numeric::new_with_scale(v, frac.len() as u8))
}

/// Enlaza un valor como parámetro de SQL Server.
fn enlazar(q: &mut tiberius::Query<'_>, v: &Valor) {
    match v {
        Valor::Nulo => q.bind(Option::<String>::None),
        Valor::Booleano(b) => q.bind(*b),
        Valor::Entero(n) => q.bind(*n),
        Valor::EnteroSinSigno(n) => match i64::try_from(*n) {
            Ok(n) => q.bind(n),
            Err(_) => q.bind(n.to_string()),
        },
        Valor::Real(x) => q.bind(*x),
        Valor::Decimal(d) => match numeric_de(d) {
            Some(n) => q.bind(n),
            None => q.bind(d.clone()),
        },
        Valor::Texto(s) => q.bind(s.clone()),
        Valor::Binario(b) => q.bind(b.clone()),
        Valor::Fecha(d) => q.bind(*d),
        Valor::Hora(t) => q.bind(*t),
        Valor::FechaHora(t) => q.bind(*t),
        Valor::FechaHoraZona(t) => q.bind(*t),
        Valor::Uuid(u) => q.bind(*u),
        Valor::Json(j) => q.bind(j.to_string()),
        Valor::Lista(_) | Valor::Recortado(_) | Valor::Otro(_) => q.bind(v.mostrar()),
    }
}

// ───────────────────────────── SQL de introspección ─────────────────────────────

/// Filtro de esquemas de usuario.
fn filtro_esquema(columna: &str, ambito: &Ambito) -> String {
    match ambito {
        Ambito::Esquema { esquema, .. } => format!("{columna} = {}", Dialecto::SqlServer.literal_texto(esquema)),
        _ => format!("{columna} NOT IN ('sys', 'INFORMATION_SCHEMA')"),
    }
}

/// Consulta de objetos de `sys.objects` para el árbol.
pub fn sql_objetos(ambito: &Ambito, tipos: &[TipoObjeto]) -> String {
    let quiere = |t: TipoObjeto| tipos.is_empty() || tipos.contains(&t);
    let mut codigos = Vec::new();
    for (t, c) in [
        (TipoObjeto::Tabla, "'U'"),
        (TipoObjeto::Vista, "'V'"),
        (TipoObjeto::Procedimiento, "'P','PC'"),
        (TipoObjeto::Funcion, "'FN','IF','TF','FS','FT'"),
        (TipoObjeto::Disparador, "'TR'"),
        (TipoObjeto::Secuencia, "'SO'"),
        (TipoObjeto::Sinonimo, "'SN'"),
    ] {
        if quiere(t) {
            codigos.push(c);
        }
    }
    if codigos.is_empty() {
        codigos.push("''");
    }
    format!(
        "SELECT RTRIM(o.type), s.name, o.name, CAST(ep.value AS nvarchar(4000)), \
         CASE WHEN o.type = 'U' THEN (SELECT SUM(p.rows) FROM sys.partitions p WHERE p.object_id = o.object_id AND p.index_id IN (0, 1)) END, \
         CASE WHEN o.type IN ('U', 'V') THEN (SELECT SUM(a.total_pages) * 8192 FROM sys.partitions p JOIN sys.allocation_units a ON a.container_id = p.partition_id WHERE p.object_id = o.object_id) END, \
         o.create_date, o.modify_date, po.name \
         FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id \
         LEFT JOIN sys.objects po ON po.object_id = o.parent_object_id \
         LEFT JOIN sys.extended_properties ep ON ep.major_id = o.object_id AND ep.minor_id = 0 AND ep.class = 1 AND ep.name = 'MS_Description' \
         WHERE o.is_ms_shipped = 0 AND RTRIM(o.type) IN ({}) AND {} ORDER BY s.name, o.name",
        codigos.join(","),
        filtro_esquema("s.name", ambito)
    )
}

/// Acción referencial de `sys.foreign_keys` (`NO_ACTION` = ninguna).
fn accion(t: &str) -> Option<String> {
    match t {
        "" | "NO_ACTION" => None,
        otro => Some(otro.replace('_', " ")),
    }
}

/// CREATE TABLE a partir del detalle (pura, para poder probarla).
/// `identidades`: columna → (semilla, incremento).
pub fn ddl_tabla(det: &DetalleTabla, identidades: &[(String, String, String)], computadas_persistidas: &[String]) -> String {
    let d = Dialecto::SqlServer;
    let esquema = det.resumen.objeto.esquema.as_deref().unwrap_or("dbo");
    let nombre = format!("{}.{}", d.citar(esquema), d.citar(&det.resumen.objeto.nombre));
    let mut lineas: Vec<String> = det
        .columnas
        .iter()
        .map(|c| {
            if let Some(g) = &c.generada {
                let persistida = if computadas_persistidas.contains(&c.nombre) { " PERSISTED" } else { "" };
                return format!("    {} AS {g}{persistida}", d.citar(&c.nombre));
            }
            let mut l = format!("    {} {}", d.citar(&c.nombre), c.tipo_servidor);
            if let Some((_, semilla, inc)) = identidades.iter().find(|(n, _, _)| *n == c.nombre) {
                l.push_str(&format!(" IDENTITY({semilla},{inc})"));
            }
            if let Some(co) = &c.intercalacion {
                l.push_str(&format!(" COLLATE {co}"));
            }
            l.push_str(if c.nulable { " NULL" } else { " NOT NULL" });
            if let Some(def) = &c.defecto {
                l.push_str(&format!(" DEFAULT {def}"));
            }
            l
        })
        .collect();
    let lista = |cols: &[ColumnaIndice]| {
        cols.iter().map(|c| format!("{}{}", d.citar(&c.expresion), if c.descendente { " DESC" } else { "" })).collect::<Vec<_>>().join(", ")
    };
    for i in det.indices.iter().filter(|i| i.primario) {
        let clase = if i.metodo.as_deref() == Some("CLUSTERED") { " CLUSTERED" } else { " NONCLUSTERED" };
        lineas.push(format!("    CONSTRAINT {} PRIMARY KEY{clase} ({})", d.citar(&i.nombre), lista(&i.columnas)));
    }
    for r in &det.restricciones {
        match r.tipo {
            TipoRestriccion::Unica => {
                let n = r.nombre.as_deref().unwrap_or("");
                let cols: Vec<String> = r.columnas.iter().map(|c| d.citar(c)).collect();
                lineas.push(format!("    CONSTRAINT {} UNIQUE ({})", d.citar(n), cols.join(", ")));
            }
            TipoRestriccion::Comprobacion => {
                let n = r.nombre.as_deref().unwrap_or("");
                lineas.push(format!("    CONSTRAINT {} CHECK {}", d.citar(n), r.expresion.as_deref().unwrap_or("")));
            }
            TipoRestriccion::Exclusion => {}
        }
    }
    for f in &det.foraneas {
        let cols: Vec<String> = f.columnas.iter().map(|c| d.citar(c)).collect();
        let dest: Vec<String> = f.columnas_destino.iter().map(|c| d.citar(c)).collect();
        let destino = format!("{}.{}", d.citar(f.destino.esquema.as_deref().unwrap_or("dbo")), d.citar(&f.destino.nombre));
        let mut l = format!(
            "    CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {destino} ({})",
            d.citar(f.nombre.as_deref().unwrap_or("")),
            cols.join(", "),
            dest.join(", ")
        );
        if let Some(a) = &f.al_borrar {
            l.push_str(&format!(" ON DELETE {a}"));
        }
        if let Some(a) = &f.al_actualizar {
            l.push_str(&format!(" ON UPDATE {a}"));
        }
        lineas.push(l);
    }
    let mut s = format!("CREATE TABLE {nombre} (\n{}\n);\nGO\n", lineas.join(",\n"));
    let unicas: Vec<&str> = det.restricciones.iter().filter(|r| r.tipo == TipoRestriccion::Unica).filter_map(|r| r.nombre.as_deref()).collect();
    for i in det.indices.iter().filter(|i| !i.primario && !unicas.contains(&i.nombre.as_str())) {
        let unico = if i.unico { "UNIQUE " } else { "" };
        let clase = i.metodo.as_deref().filter(|m| *m == "CLUSTERED" || *m == "NONCLUSTERED").map(|m| format!("{m} ")).unwrap_or_default();
        s.push_str(&format!("CREATE {unico}{clase}INDEX {} ON {nombre} ({})", d.citar(&i.nombre), lista(&i.columnas)));
        if !i.incluidas.is_empty() {
            let inc: Vec<String> = i.incluidas.iter().map(|c| d.citar(c)).collect();
            s.push_str(&format!(" INCLUDE ({})", inc.join(", ")));
        }
        if let Some(c) = &i.condicion {
            s.push_str(&format!(" WHERE {c}"));
        }
        s.push_str(";\nGO\n");
    }
    for t in &det.disparadores {
        if let Some(def) = &t.definicion {
            s.push_str(&format!("{}\nGO\n", def.trim()));
        }
    }
    s
}

// ───────────────────────────── Sesión ─────────────────────────────

impl SesionSqlServer {
    fn lit(t: &str) -> String {
        Dialecto::SqlServer.literal_texto(t)
    }

    async fn texto_unico(&mut self, sql: &str) -> Result<Option<String>> {
        Ok(self.textos(sql).await?.into_iter().next().and_then(|f| f.o(0)))
    }

    /// Vuelve a abrir la conexión (tras cancelar) en la base actual.
    async fn reconectar(&mut self) -> Result<()> {
        let base = self.info.as_ref().and_then(|i| i.base_actual.clone());
        let cliente = conectar_tds(&self.destino, base.as_deref()).await?;
        let vieja = std::mem::replace(&mut self.cliente, cliente);
        drop(vieja);
        self.en_transaccion = false;
        let esquema = self.info.as_ref().and_then(|i| i.esquema_actual.clone());
        self.info = None;
        self.info().await?;
        if let Some(i) = self.info.as_mut() {
            i.esquema_actual = esquema.or(i.esquema_actual.take());
        }
        Ok(())
    }

    /// `object_id` de un objeto (o error si no existe). Con la base, el
    /// nombre de tres partes: `OBJECT_ID('[CONTABILIDAD].[dbo].[X]')` lo busca
    /// en CONTABILIDAD aunque la sesión esté en otra base.
    async fn id_objeto(&mut self, o: &RefObjeto) -> Result<String> {
        let d = Dialecto::SqlServer;
        let esquema = o.esquema.clone().unwrap_or_else(|| "dbo".into());
        let mut nombre = format!("{}.{}", d.citar(&esquema), d.citar(&o.nombre));
        if let Some(b) = o.base.as_deref().filter(|b| !b.is_empty()) {
            nombre = format!("{}.{nombre}", d.citar(b));
        }
        self.texto_unico(&format!("SELECT OBJECT_ID({})", Self::lit(&nombre)))
            .await?
            .ok_or_else(|| Error::Configuracion(format!("no existe «{esquema}.{}»", o.nombre)))
    }

    /// Pasa a otra base para leer sus metadatos (la introspección de otra
    /// base necesita su contexto para `sys.*`, `TYPE_NAME`…) y devuelve la
    /// base a la que hay que volver con [`Self::volver`]. La base anotada
    /// en `info` sigue a la sesión, así que lo que se lee entretanto
    /// (claves foráneas, catálogo) se etiqueta con la base buena.
    async fn en_base(&mut self, base: Option<&str>) -> Result<Option<String>> {
        let actual = self.info().await?.base_actual;
        match base {
            Some(b) if Some(b) != actual.as_deref() => {
                self.simple(&format!("USE {}", Dialecto::SqlServer.citar(b))).await?;
                if let Some(i) = self.info.as_mut() {
                    i.base_actual = Some(b.to_string());
                }
                Ok(actual)
            }
            _ => Ok(None),
        }
    }

    /// Vuelve a la base de antes de [`Self::en_base`]. Si no puede (la base
    /// ya no existe, se han perdido los permisos), olvida la base anotada
    /// para que la próxima vez se lea `DB_NAME()` en vez de dar por hecho
    /// que la sesión está donde no está.
    async fn volver(&mut self, anterior: Option<String>) {
        if let Some(b) = anterior {
            match self.simple(&format!("USE {}", Dialecto::SqlServer.citar(&b))).await {
                Ok(_) => {
                    if let Some(i) = self.info.as_mut() {
                        i.base_actual = Some(b);
                    }
                }
                Err(_) => self.info = None,
            }
        }
    }

    async fn secuencia_aqui(&mut self, objeto: &RefObjeto) -> Result<DetalleSecuencia> {
        let id = self.id_objeto(objeto).await?;
        let f = self
            .textos(&format!(
                "SELECT TYPE_NAME(user_type_id), CAST(start_value AS bigint), CAST(increment AS bigint), CAST(minimum_value AS bigint), \
                 CAST(maximum_value AS bigint), is_cycling, CAST(current_value AS bigint) FROM sys.sequences WHERE object_id = {id}"
            ))
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| Error::Configuracion(format!("«{}» no es una secuencia", objeto.nombre)))?;
        Ok(DetalleSecuencia {
            objeto: objeto.clone(),
            tipo: f.o(0),
            ultimo: f.n(6),
            inicio: f.n(1).unwrap_or(1),
            incremento: f.n(2).unwrap_or(1),
            minimo: f.n(3),
            maximo: f.n(4),
            ciclica: f.b(5),
            propietaria: None,
        })
    }

    async fn foraneas(&mut self, filtro: &str) -> Result<Vec<ClaveForanea>> {
        let base = self.info.as_ref().and_then(|i| i.base_actual.clone());
        let sql = format!(
            "SELECT fk.name, SCHEMA_NAME(tp.schema_id), tp.name, cp.name, SCHEMA_NAME(tr.schema_id), tr.name, cr.name, \
             fk.delete_referential_action_desc, fk.update_referential_action_desc \
             FROM sys.foreign_keys fk JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id \
             JOIN sys.tables tp ON tp.object_id = fk.parent_object_id \
             JOIN sys.columns cp ON cp.object_id = fkc.parent_object_id AND cp.column_id = fkc.parent_column_id \
             JOIN sys.tables tr ON tr.object_id = fk.referenced_object_id \
             JOIN sys.columns cr ON cr.object_id = fkc.referenced_object_id AND cr.column_id = fkc.referenced_column_id \
             WHERE {filtro} ORDER BY 2, 3, fk.name, fkc.constraint_column_id"
        );
        let mut r: Vec<ClaveForanea> = Vec::new();
        for f in self.textos(&sql).await? {
            let objeto = |e: String, n: String| RefObjeto { base: base.clone(), esquema: Some(e), nombre: n, tipo: TipoObjeto::Tabla };
            if !matches!(r.last(), Some(fk) if fk.nombre == f.o(0) && fk.tabla.nombre == f.s(2)) {
                r.push(ClaveForanea {
                    nombre: f.o(0),
                    tabla: objeto(f.s(1), f.s(2)),
                    columnas: vec![],
                    destino: objeto(f.s(4), f.s(5)),
                    columnas_destino: vec![],
                    al_borrar: accion(&f.s(7)),
                    al_actualizar: accion(&f.s(8)),
                });
            }
            let fk = r.last_mut().expect("recién añadida");
            fk.columnas.push(f.s(3));
            fk.columnas_destino.push(f.s(6));
        }
        Ok(r)
    }

    /// Ejecuta un lote y entrega sus conjuntos al ejecutor.
    async fn lote(&mut self, sql: &str, parametros: &[Valor], ej: &mut Ejecutor<'_>) -> Result<Fin> {
        let limite = ej.peticion.tiempo_limite;
        let plazo = limite.map(|d| tokio::time::Instant::now() + d);
        let control = ej.control.clone();
        let max = ej.max_bytes();
        let abrir = async {
            if parametros.is_empty() {
                self.cliente.simple_query(sql).await
            } else {
                let mut q = tiberius::Query::new(sql);
                for p in parametros {
                    enlazar(&mut q, p);
                }
                q.query(&mut self.cliente).await
            }
        };
        let mut flujo = match abrir.await {
            Ok(f) => f,
            Err(e) => return Ok(Fin::Fallo(error_de_sentencia(e)?)),
        };
        let mut abierto = false;
        let mut dinero: Vec<bool> = Vec::new();
        let mut descartando = false;
        loop {
            let siguiente = tokio::select! {
                biased;
                _ = control.cancelacion.esperar() => {
                    ej.incompleto();
                    return Ok(Fin::Cancelada);
                }
                _ = async {
                    match plazo {
                        Some(p) => tokio::time::sleep_until(p).await,
                        None => std::future::pending().await,
                    }
                } => {
                    ej.incompleto();
                    return Ok(Fin::TiempoAgotado(limite.unwrap_or_default()));
                }
                s = flujo.try_next() => s,
            };
            match siguiente {
                Ok(None) => break,
                Ok(Some(QueryItem::Metadata(m))) => {
                    if abierto {
                        ej.fin_conjunto().await;
                    }
                    dinero = m.columns().iter().map(|c| matches!(c.column_type(), ColumnType::Money | ColumnType::Money4)).collect();
                    ej.columnas(columnas_tds(m.columns())).await;
                    abierto = true;
                    descartando = false;
                }
                Ok(Some(QueryItem::Row(r))) => {
                    if descartando {
                        continue;
                    }
                    let fila: Fila = r
                        .into_iter()
                        .enumerate()
                        .map(|(i, d)| if dinero.get(i) == Some(&true) { dinero_tds(&d) } else { valor_tds(&d, max) })
                        .collect();
                    match ej.fila(fila).await {
                        Paso::Seguir => {}
                        Paso::Parar => descartando = true,
                        Paso::Cancelado => return Ok(Fin::Cancelada),
                    }
                }
                Err(e) => {
                    if abierto {
                        ej.incompleto();
                    }
                    return Ok(Fin::Fallo(error_de_sentencia(e)?));
                }
            }
        }
        if abierto {
            ej.fin_conjunto().await;
        }
        Ok(Fin::Bien)
    }
}

#[async_trait]
impl Basica for SesionSqlServer {
    fn dialecto_basico(&self) -> Dialecto {
        Dialecto::SqlServer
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
        let fin = self.lote(sql, parametros, ej).await?;
        match fin {
            Fin::Cancelada | Fin::TiempoAgotado(_) => {
                let habia = self.en_transaccion;
                let _ = self.cancelador.cancelar().await;
                self.reconectar().await?;
                ej.mensaje(
                    NivelMensaje::Aviso,
                    if habia {
                        "SQL Server no permite interrumpir una consulta sin cerrar la conexión: se ha vuelto a abrir y la transacción abierta se ha perdido".into()
                    } else {
                        "SQL Server no permite interrumpir una consulta sin cerrar la conexión: se ha vuelto a abrir".into()
                    },
                )
                .await;
            }
            Fin::Bien if ej.clase() == ClaseSentencia::Modificacion && parametros.is_empty() => {
                if let Ok(Some(n)) = self.texto_unico("SELECT @@ROWCOUNT").await
                    && let Ok(n) = n.parse()
                {
                    ej.sumar_afectadas(n);
                }
            }
            _ => {}
        }
        Ok(fin)
    }

    async fn simple(&mut self, sql: &str) -> Result<u64> {
        let r = self.cliente.simple_query(sql).await.map_err(|e| error_de_sentencia(e).map(Error::Servidor).unwrap_or_else(|e| e))?;
        r.into_results().await.map_err(|e| error_de_sentencia(e).map(Error::Servidor).unwrap_or_else(|e| e))?;
        Ok(0)
    }

    async fn preparada(&mut self, sql: &str, parametros: &[Valor], devolver: bool) -> Result<(u64, Vec<Vec<ColumnaValor>>)> {
        let mut q = tiberius::Query::new(sql);
        for p in parametros {
            enlazar(&mut q, p);
        }
        let error = |e| error_de_sentencia(e).map(Error::Servidor).unwrap_or_else(|e| e);
        if devolver {
            let flujo = q.query(&mut self.cliente).await.map_err(error)?;
            let filas = flujo.into_first_result().await.map_err(error)?;
            let r: Vec<Vec<ColumnaValor>> = filas
                .into_iter()
                .map(|f| {
                    let nombres: Vec<String> = f.columns().iter().map(|c| c.name().to_string()).collect();
                    nombres.into_iter().zip(f.into_iter().map(|d| valor_tds(&d, 0))).collect()
                })
                .collect();
            Ok((r.len() as u64, r))
        } else {
            // Solo el recuento de la sentencia: con NOCOUNT OFF, los
            // disparadores (una tabla de auditoría, por ejemplo) añaden sus
            // propias filas afectadas y la suma no sería 1.
            let mut q = tiberius::Query::new(con_recuento(sql));
            for p in parametros {
                enlazar(&mut q, p);
            }
            let flujo = q.query(&mut self.cliente).await.map_err(error)?;
            let conjuntos = flujo.into_results().await.map_err(error)?;
            let n = conjuntos
                .last()
                .and_then(|c| c.first())
                .and_then(|f| f.get::<i32, _>(0))
                .unwrap_or(0);
            Ok((n.max(0) as u64, vec![]))
        }
    }

    async fn textos(&mut self, sql: &str) -> Result<Vec<FilaTexto>> {
        let flujo = self.cliente.simple_query(sql).await.map_err(|e| error_de_sentencia(e).map(Error::Servidor).unwrap_or_else(|e| e))?;
        let conjuntos = flujo.into_results().await.map_err(|e| error_de_sentencia(e).map(Error::Servidor).unwrap_or_else(|e| e))?;
        Ok(conjuntos.into_iter().next_back().unwrap_or_default().into_iter().map(|f| FilaTexto(f.into_iter().map(|d| texto_tds(&d)).collect())).collect())
    }

    async fn consultar_transaccion(&mut self) -> Result<bool> {
        Ok(self.texto_unico("SELECT @@TRANCOUNT").await?.is_some_and(|n| n != "0"))
    }
}

#[async_trait]
impl Sesion for SesionSqlServer {
    fn motor(&self) -> Motor {
        Motor::SqlServer
    }

    async fn info(&mut self) -> Result<InfoServidor> {
        if let Some(i) = &self.info {
            return Ok(i.clone());
        }
        let f = self
            .textos(
                "SELECT @@VERSION, SUSER_SNAME(), DB_NAME(), SCHEMA_NAME(), @@SPID, CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(50)), \
                 CAST(DATABASEPROPERTYEX(DB_NAME(), 'Updateability') AS nvarchar(20))",
            )
            .await?
            .into_iter()
            .next()
            .unwrap_or_default();
        let mut partes = f.s(5).split('.').map(|p| p.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>().into_iter();
        let version = (partes.next().unwrap_or(0), partes.next().unwrap_or(0));
        let spid = f.n(4).unwrap_or(0);
        self.cancelador.spid.store(spid, Ordering::SeqCst);
        let i = InfoServidor {
            motor: Motor::SqlServer,
            version_texto: f.s(0).lines().next().unwrap_or("").trim().to_string(),
            version,
            usuario: f.s(1),
            base_actual: f.o(2),
            esquema_actual: f.o(3),
            id_sesion: Some(spid.to_string()),
            zona_horaria: None,
            solo_lectura: f.s(6) == "READ_ONLY" || self.destino.perfil.solo_lectura,
            // Con «Desactivado» solo se cifra el inicio de sesión.
            cifrada: Some(self.destino.perfil.tls.modo != ModoTls::Desactivado),
            cifrado_antiguo: false,
        };
        self.info = Some(i.clone());
        Ok(i)
    }

    async fn usar(&mut self, ambito: &Ambito) -> Result<()> {
        let (base, esquema) = match ambito {
            Ambito::Servidor => return Ok(()),
            Ambito::Base(b) => (Some(b.clone()), None),
            Ambito::Esquema { base, esquema } => (base.clone(), Some(esquema.clone())),
        };
        if let Some(b) = &base {
            self.simple(&format!("USE {}", Dialecto::SqlServer.citar(b))).await?;
        }
        if let Some(i) = self.info.as_mut() {
            if base.is_some() {
                i.base_actual = base;
            }
            // SQL Server no cambia el esquema por defecto de la sesión: se
            // recuerda para la interfaz y el autocompletado.
            if esquema.is_some() {
                i.esquema_actual = esquema;
            }
        }
        Ok(())
    }

    async fn ejecutar(&mut self, peticion: &Peticion, salida: &Salida, control: &Control) -> Result<ResumenEjecucion> {
        let r = comun::ejecutar_script(self, peticion, salida, control).await;
        // Un USE del script cambia la base de la sesión. Se busca «USE» sin
        // más (también vale `USE[x]` o `USE` con un salto de línea detrás):
        // releer DB_NAME() de más no cuesta nada; no releerlo dejaría la
        // base anotada desfasada, y con ella las reconexiones.
        if peticion.sql.to_ascii_uppercase().contains("USE")
            && let Ok(b) = self.texto_unico("SELECT DB_NAME()").await
            && let Some(i) = self.info.as_mut()
        {
            i.base_actual = b;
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
                "SELECT d.name, SUSER_SNAME(d.owner_sid), d.collation_name, \
                 CASE WHEN d.database_id <= 4 THEN 1 ELSE 0 END, CASE WHEN d.state = 0 AND HAS_DBACCESS(d.name) = 1 THEN 1 ELSE 0 END \
                 FROM sys.databases d ORDER BY 4, 1",
            )
            .await?;
        Ok(filas
            .iter()
            .map(|f| BaseDatos {
                nombre: f.s(0),
                propietario: f.o(1),
                codificacion: None,
                intercalacion: f.o(2),
                tamano_bytes: None,
                es_sistema: f.b(3),
                accesible: f.b(4),
            })
            .collect())
    }

    async fn esquemas(&mut self, base: Option<&str>) -> Result<Vec<Esquema>> {
        let anterior = self.en_base(base).await?;
        let r = self
            .textos(
                "SELECT s.name, p.name, CASE WHEN s.name IN ('sys', 'INFORMATION_SCHEMA', 'guest') OR s.schema_id >= 16384 THEN 1 ELSE 0 END, \
                 (SELECT SUM(a.total_pages) * 8192 FROM sys.objects o JOIN sys.partitions pa ON pa.object_id = o.object_id \
                  JOIN sys.allocation_units a ON a.container_id = pa.partition_id WHERE o.schema_id = s.schema_id), DB_NAME() \
                 FROM sys.schemas s LEFT JOIN sys.database_principals p ON p.principal_id = s.principal_id ORDER BY 3, 1",
            )
            .await;
        self.volver(anterior).await;
        Ok(r?
            .iter()
            .map(|f| Esquema { base: f.o(4), nombre: f.s(0), propietario: f.o(1), es_sistema: f.b(2), tamano_bytes: f.u(3) })
            .collect())
    }

    async fn objetos(&mut self, ambito: &Ambito, tipos: &[TipoObjeto]) -> Result<Vec<ObjetoResumen>> {
        let base_pedida = match ambito {
            Ambito::Base(b) | Ambito::Esquema { base: Some(b), .. } => Some(b.clone()),
            _ => None,
        };
        let anterior = self.en_base(base_pedida.as_deref()).await?;
        let r = async {
            let base = self.texto_unico("SELECT DB_NAME()").await?;
            let quiere = |t: TipoObjeto| tipos.is_empty() || tipos.contains(&t);
            let mut r = Vec::new();
            for f in self.textos(&sql_objetos(ambito, tipos)).await? {
                let tipo = match f.s(0).as_str() {
                    "U" => TipoObjeto::Tabla,
                    "V" => TipoObjeto::Vista,
                    "P" | "PC" => TipoObjeto::Procedimiento,
                    "TR" => TipoObjeto::Disparador,
                    "SO" => TipoObjeto::Secuencia,
                    "SN" => TipoObjeto::Sinonimo,
                    _ => TipoObjeto::Funcion,
                };
                r.push(ObjetoResumen {
                    objeto: RefObjeto { base: base.clone(), esquema: f.o(1), nombre: f.s(2), tipo },
                    comentario: f.o(3),
                    filas_aprox: f.u(4),
                    tamano_bytes: f.u(5),
                    creado: f.fecha(6),
                    modificado: f.fecha(7),
                    tabla: f.o(8),
                });
            }
            if quiere(TipoObjeto::Indice) {
                let sql = format!(
                    "SELECT s.name, i.name, o.name FROM sys.indexes i JOIN sys.objects o ON o.object_id = i.object_id \
                     JOIN sys.schemas s ON s.schema_id = o.schema_id WHERE i.name IS NOT NULL AND o.is_ms_shipped = 0 AND o.type IN ('U', 'V') AND {} ORDER BY 1, 3, 2",
                    filtro_esquema("s.name", ambito)
                );
                for f in self.textos(&sql).await? {
                    r.push(ObjetoResumen {
                        objeto: RefObjeto { base: base.clone(), esquema: f.o(0), nombre: f.s(1), tipo: TipoObjeto::Indice },
                        comentario: None,
                        filas_aprox: None,
                        tamano_bytes: None,
                        creado: None,
                        modificado: None,
                        tabla: f.o(2),
                    });
                }
            }
            if quiere(TipoObjeto::Tipo) {
                let sql = format!(
                    "SELECT s.name, t.name FROM sys.types t JOIN sys.schemas s ON s.schema_id = t.schema_id WHERE t.is_user_defined = 1 AND {} ORDER BY 1, 2",
                    filtro_esquema("s.name", ambito)
                );
                for f in self.textos(&sql).await? {
                    r.push(ObjetoResumen {
                        objeto: RefObjeto { base: base.clone(), esquema: f.o(0), nombre: f.s(1), tipo: TipoObjeto::Tipo },
                        comentario: None,
                        filas_aprox: None,
                        tamano_bytes: None,
                        creado: None,
                        modificado: None,
                        tabla: None,
                    });
                }
            }
            Ok(r)
        }
        .await;
        self.volver(anterior).await;
        r
    }

    async fn detalle_tabla(&mut self, objeto: &RefObjeto) -> Result<DetalleTabla> {
        let anterior = self.en_base(objeto.base.as_deref()).await?;
        let r = async {
            let id = self.id_objeto(objeto).await?;
            let filas = self
                .textos(&format!(
                    "SELECT c.column_id, c.name, TYPE_NAME(c.user_type_id), c.max_length, c.precision, c.scale, c.is_nullable, \
                     OBJECT_DEFINITION(c.default_object_id), c.is_identity, cc.definition, CAST(ep.value AS nvarchar(4000)), \
                     CASE WHEN c.collation_name <> CAST(DATABASEPROPERTYEX(DB_NAME(), 'Collation') AS sysname) THEN c.collation_name END, cc.is_persisted \
                     FROM sys.columns c LEFT JOIN sys.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id \
                     LEFT JOIN sys.extended_properties ep ON ep.major_id = c.object_id AND ep.minor_id = c.column_id AND ep.class = 1 AND ep.name = 'MS_Description' \
                     WHERE c.object_id = {id} ORDER BY c.column_id"
                ))
                .await?;
            let columnas: Vec<ColumnaTabla> = filas
                .iter()
                .map(|f| {
                    let tipo = f.s(2);
                    let (ml, p, e) = (f.n(3).unwrap_or(0), f.n(4).unwrap_or(0), f.n(5).unwrap_or(0));
                    let completo = tipo_completo(&tipo, ml, p, e);
                    let (longitud, precision, escala) = match tipo_logico(&tipo) {
                        TipoLogico::Texto | TipoLogico::Binario if ml > 0 => {
                            (Some(if tipo.starts_with('n') { ml / 2 } else { ml } as u32), None, None)
                        }
                        TipoLogico::Decimal => (None, u8::try_from(p).ok(), u8::try_from(e).ok()),
                        _ => (None, None, None),
                    };
                    ColumnaTabla {
                        posicion: f.n(0).unwrap_or(0) as u32,
                        nombre: f.s(1),
                        tipo: tipo_logico(&tipo),
                        tipo_servidor: completo,
                        nulable: f.b(6),
                        defecto: f.o(7),
                        autoincremento: f.b(8),
                        generada: f.o(9),
                        comentario: f.o(10),
                        intercalacion: f.o(11),
                        longitud,
                        precision,
                        escala,
                    }
                })
                .collect();
            let filas = self
                .textos(&format!(
                    "SELECT i.name, i.is_unique, i.is_primary_key, i.type_desc, i.filter_definition, i.is_unique_constraint, \
                     ic.is_included_column, ic.is_descending_key, c.name \
                     FROM sys.indexes i JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                     JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                     WHERE i.object_id = {id} AND i.name IS NOT NULL \
                     ORDER BY i.is_primary_key DESC, i.name, ic.is_included_column, ic.key_ordinal, ic.index_column_id"
                ))
                .await?;
            let mut indices: Vec<Indice> = Vec::new();
            let mut unicas: Vec<String> = Vec::new();
            for f in &filas {
                if indices.last().is_none_or(|i| i.nombre != f.s(0)) {
                    if f.b(5) {
                        unicas.push(f.s(0));
                    }
                    indices.push(Indice {
                        nombre: f.s(0),
                        columnas: vec![],
                        incluidas: vec![],
                        unico: f.b(1),
                        primario: f.b(2),
                        metodo: f.o(3),
                        condicion: f.o(4),
                        tamano_bytes: None,
                    });
                }
                let i = indices.last_mut().expect("recién añadido");
                if f.b(6) {
                    i.incluidas.push(f.s(8));
                } else {
                    i.columnas.push(ColumnaIndice { expresion: f.s(8), descendente: f.b(7) });
                }
            }
            let clave_primaria = indices
                .iter()
                .find(|i| i.primario)
                .map(|i| ClavePrimaria { nombre: Some(i.nombre.clone()), columnas: i.columnas.iter().map(|c| c.expresion.clone()).collect() });
            let mut restricciones: Vec<Restriccion> = indices
                .iter()
                .filter(|i| unicas.contains(&i.nombre))
                .map(|i| Restriccion {
                    nombre: Some(i.nombre.clone()),
                    tipo: TipoRestriccion::Unica,
                    columnas: i.columnas.iter().map(|c| c.expresion.clone()).collect(),
                    expresion: None,
                })
                .collect();
            for f in self.textos(&format!("SELECT name, definition FROM sys.check_constraints WHERE parent_object_id = {id} ORDER BY name")).await? {
                restricciones.push(Restriccion { nombre: f.o(0), tipo: TipoRestriccion::Comprobacion, columnas: vec![], expresion: f.o(1) });
            }
            let foraneas = self.foraneas(&format!("fk.parent_object_id = {id}")).await?;
            let referenciada_por = self.foraneas(&format!("fk.referenced_object_id = {id}")).await?;
            let filas = self
                .textos(&format!(
                    "SELECT t.name, t.is_disabled, t.is_instead_of_trigger, OBJECT_DEFINITION(t.object_id), te.type_desc \
                     FROM sys.triggers t LEFT JOIN sys.trigger_events te ON te.object_id = t.object_id WHERE t.parent_id = {id} ORDER BY t.name"
                ))
                .await?;
            let mut disparadores: Vec<Disparador> = Vec::new();
            for f in filas {
                if disparadores.last().is_none_or(|d| d.nombre != f.s(0)) {
                    disparadores.push(Disparador {
                        nombre: f.s(0),
                        tabla: objeto.nombre.clone(),
                        momento: if f.b(2) { "INSTEAD OF" } else { "AFTER" }.into(),
                        eventos: vec![],
                        por_fila: false,
                        activo: !f.b(1),
                        definicion: f.o(3),
                    });
                }
                if let Some(e) = f.o(4) {
                    disparadores.last_mut().expect("recién añadido").eventos.push(e);
                }
            }
            let f = self
                .textos(&format!(
                    "SELECT RTRIM(o.type), SCHEMA_NAME(o.schema_id), CAST(ep.value AS nvarchar(4000)), \
                     (SELECT SUM(p.rows) FROM sys.partitions p WHERE p.object_id = o.object_id AND p.index_id IN (0, 1)), \
                     (SELECT SUM(a.total_pages) * 8192 FROM sys.partitions p JOIN sys.allocation_units a ON a.container_id = p.partition_id WHERE p.object_id = o.object_id), \
                     o.create_date, o.modify_date, OBJECT_DEFINITION(o.object_id), DB_NAME() \
                     FROM sys.objects o LEFT JOIN sys.extended_properties ep ON ep.major_id = o.object_id AND ep.minor_id = 0 AND ep.class = 1 AND ep.name = 'MS_Description' \
                     WHERE o.object_id = {id}"
                ))
                .await?
                .into_iter()
                .next()
                .unwrap_or_default();
            let es_vista = f.s(0) == "V";
            let tipo = if es_vista { TipoObjeto::Vista } else { TipoObjeto::Tabla };
            Ok(DetalleTabla {
                resumen: ObjetoResumen {
                    objeto: RefObjeto { base: f.o(8), esquema: f.o(1), nombre: objeto.nombre.clone(), tipo },
                    comentario: f.o(2),
                    filas_aprox: if es_vista { None } else { f.u(3) },
                    tamano_bytes: f.u(4),
                    creado: f.fecha(5),
                    modificado: f.fecha(6),
                    tabla: None,
                },
                columnas,
                clave_primaria,
                foraneas,
                referenciada_por,
                indices,
                restricciones,
                disparadores,
                definicion_vista: if es_vista { f.o(7) } else { None },
                opciones: vec![],
            })
        }
        .await;
        self.volver(anterior).await;
        r
    }

    async fn detalle_rutina(&mut self, objeto: &RefObjeto) -> Result<DetalleRutina> {
        let anterior = self.en_base(objeto.base.as_deref()).await?;
        let r = async {
            let id = self.id_objeto(objeto).await?;
            let f = self
                .textos(&format!(
                    "SELECT RTRIM(o.type), OBJECT_DEFINITION(o.object_id), CAST(ep.value AS nvarchar(4000)), SCHEMA_NAME(o.schema_id) FROM sys.objects o \
                     LEFT JOIN sys.extended_properties ep ON ep.major_id = o.object_id AND ep.minor_id = 0 AND ep.class = 1 AND ep.name = 'MS_Description' \
                     WHERE o.object_id = {id}"
                ))
                .await?
                .into_iter()
                .next()
                .unwrap_or_default();
            let params = self
                .textos(&format!(
                    "SELECT p.parameter_id, p.name, TYPE_NAME(p.user_type_id), p.max_length, p.precision, p.scale, p.is_output \
                     FROM sys.parameters p WHERE p.object_id = {id} ORDER BY p.parameter_id"
                ))
                .await?;
            let mut retorno = None;
            let mut parametros = Vec::new();
            for p in params {
                let tipo = tipo_completo(&p.s(2), p.n(3).unwrap_or(0), p.n(4).unwrap_or(0), p.n(5).unwrap_or(0));
                if p.n(0) == Some(0) {
                    retorno = Some(tipo);
                    continue;
                }
                parametros.push(ParametroRutina {
                    nombre: p.nv(1),
                    tipo,
                    modo: if p.b(6) { "INOUT" } else { "IN" }.into(),
                    defecto: None,
                });
            }
            let clase = f.s(0);
            if retorno.is_none() && matches!(clase.as_str(), "IF" | "TF") {
                retorno = Some("TABLE".into());
            }
            Ok(DetalleRutina {
                objeto: RefObjeto {
                    tipo: if matches!(clase.as_str(), "P" | "PC") { TipoObjeto::Procedimiento } else { TipoObjeto::Funcion },
                    esquema: f.o(3),
                    ..objeto.clone()
                },
                parametros,
                retorno,
                lenguaje: Some(if matches!(clase.as_str(), "PC" | "FS" | "FT") { "CLR" } else { "T-SQL" }.into()),
                determinista: None,
                definicion: f.o(1),
                comentario: f.o(2),
            })
        }
        .await;
        self.volver(anterior).await;
        r
    }

    async fn detalle_secuencia(&mut self, objeto: &RefObjeto) -> Result<DetalleSecuencia> {
        // `sys.sequences` es de cada base: se lee en la del objeto.
        let anterior = self.en_base(objeto.base.as_deref()).await?;
        let r = self.secuencia_aqui(objeto).await;
        self.volver(anterior).await;
        r
    }

    async fn ddl(&mut self, objeto: &RefObjeto) -> Result<String> {
        let d = Dialecto::SqlServer;
        let esquema = objeto.esquema.clone().unwrap_or_else(|| "dbo".into());
        let nombre = format!("{}.{}", d.citar(&esquema), d.citar(&objeto.nombre));
        match objeto.tipo {
            TipoObjeto::Tabla => {
                let det = self.detalle_tabla(objeto).await?;
                let anterior = self.en_base(objeto.base.as_deref()).await?;
                let id = self.id_objeto(objeto).await;
                let extra = match id {
                    Ok(id) => {
                        let identidades = self
                            .textos(&format!("SELECT name, CAST(seed_value AS nvarchar(40)), CAST(increment_value AS nvarchar(40)) FROM sys.identity_columns WHERE object_id = {id}"))
                            .await
                            .unwrap_or_default()
                            .into_iter()
                            .map(|f| (f.s(0), f.s(1), f.s(2)))
                            .collect::<Vec<_>>();
                        let persistidas = self
                            .textos(&format!("SELECT name FROM sys.computed_columns WHERE object_id = {id} AND is_persisted = 1"))
                            .await
                            .unwrap_or_default()
                            .into_iter()
                            .map(|f| f.s(0))
                            .collect::<Vec<_>>();
                        Ok((identidades, persistidas))
                    }
                    Err(e) => Err(e),
                };
                self.volver(anterior).await;
                let (identidades, persistidas) = extra?;
                Ok(ddl_tabla(&det, &identidades, &persistidas))
            }
            TipoObjeto::Vista | TipoObjeto::Procedimiento | TipoObjeto::Funcion | TipoObjeto::Disparador => {
                let anterior = self.en_base(objeto.base.as_deref()).await?;
                let r = self.texto_unico(&format!("SELECT OBJECT_DEFINITION(OBJECT_ID({}))", Self::lit(&nombre))).await;
                self.volver(anterior).await;
                let def = r?.ok_or_else(|| Error::Configuracion(format!("no hay definición de «{nombre}» (¿cifrada o sin permiso?)")))?;
                Ok(format!("{}\nGO\n", def.trim()))
            }
            TipoObjeto::Secuencia => {
                let s = self.detalle_secuencia(objeto).await?;
                let mut t = format!("CREATE SEQUENCE {nombre}");
                if let Some(tipo) = &s.tipo {
                    t.push_str(&format!(" AS {tipo}"));
                }
                t.push_str(&format!(" START WITH {} INCREMENT BY {}", s.inicio, s.incremento));
                if let Some(m) = s.minimo {
                    t.push_str(&format!(" MINVALUE {m}"));
                }
                if let Some(m) = s.maximo {
                    t.push_str(&format!(" MAXVALUE {m}"));
                }
                t.push_str(if s.ciclica { " CYCLE;\nGO\n" } else { " NO CYCLE;\nGO\n" });
                Ok(t)
            }
            TipoObjeto::Sinonimo => {
                let anterior = self.en_base(objeto.base.as_deref()).await?;
                let r = async {
                    let id = self.id_objeto(objeto).await?;
                    self.texto_unico(&format!("SELECT base_object_name FROM sys.synonyms WHERE object_id = {id}")).await
                }
                .await;
                self.volver(anterior).await;
                let destino = r?.unwrap_or_default();
                Ok(format!("CREATE SYNONYM {nombre} FOR {destino};\nGO\n"))
            }
            otro => Err(Error::NoSoportado { motor: "SQL Server".into(), operacion: format!("DDL de {}", otro.plural().to_lowercase()) }),
        }
    }

    async fn catalogo(&mut self, ambito: &Ambito) -> Result<Catalogo> {
        let base = match ambito {
            Ambito::Base(b) | Ambito::Esquema { base: Some(b), .. } => Some(b.clone()),
            _ => None,
        };
        let anterior = self.en_base(base.as_deref()).await?;
        let r = async {
            let filtro = filtro_esquema("s.name", ambito);
            let esquemas = self
                .textos("SELECT name FROM sys.schemas WHERE name NOT IN ('sys', 'INFORMATION_SCHEMA', 'guest') AND schema_id < 16384 ORDER BY 1")
                .await?
                .iter()
                .map(|f| f.s(0))
                .collect();
            let filas = self
                .textos(&format!(
                    "SELECT s.name, o.name, RTRIM(o.type), c.name, TYPE_NAME(c.user_type_id), c.max_length, c.precision, c.scale, c.is_nullable, \
                     CASE WHEN EXISTS (SELECT 1 FROM sys.indexes i JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                       WHERE i.object_id = o.object_id AND i.is_primary_key = 1 AND ic.column_id = c.column_id) THEN 1 ELSE 0 END, \
                     CASE WHEN o.type = 'U' THEN (SELECT SUM(p.rows) FROM sys.partitions p WHERE p.object_id = o.object_id AND p.index_id IN (0, 1)) END \
                     FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id JOIN sys.columns c ON c.object_id = o.object_id \
                     WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0 AND {filtro} ORDER BY s.name, o.name, c.column_id"
                ))
                .await?;
            let mut tablas: Vec<TablaCat> = Vec::new();
            for f in filas {
                let (e, n) = (f.s(0), f.s(1));
                if tablas.last().is_none_or(|t| t.tabla.esquema.as_deref() != Some(&e) || t.tabla.nombre != n) {
                    tablas.push(TablaCat {
                        tabla: RefTabla::new(Some(&e), &n),
                        tipo: if f.s(2) == "V" { TipoTablaCat::Vista } else { TipoTablaCat::Tabla },
                        columnas: vec![],
                        foraneas: vec![],
                        filas_aprox: f.u(10),
                        comentario: None,
                    });
                }
                if let Some(t) = tablas.last_mut() {
                    t.columnas.push(ColumnaCat {
                        nombre: f.s(3),
                        tipo: tipo_completo(&f.s(4), f.n(5).unwrap_or(0), f.n(6).unwrap_or(0), f.n(7).unwrap_or(0)),
                        nulable: f.b(8),
                        en_clave_primaria: f.b(9),
                        comentario: None,
                    });
                }
            }
            for fk in self.foraneas(&filtro_esquema("SCHEMA_NAME(tp.schema_id)", ambito)).await? {
                if let Some(t) = tablas.iter_mut().find(|t| t.tabla.esquema == fk.tabla.esquema && t.tabla.nombre == fk.tabla.nombre) {
                    t.foraneas.push(ForaneaCat {
                        nombre: fk.nombre,
                        columnas: fk.columnas,
                        destino: RefTabla::new(fk.destino.esquema.as_deref(), &fk.destino.nombre),
                        columnas_destino: fk.columnas_destino,
                    });
                }
            }
            let filas = self
                .textos(&format!(
                    "SELECT s.name, o.name, RTRIM(o.type), p.name, TYPE_NAME(p.user_type_id), p.max_length, p.precision, p.scale \
                     FROM sys.objects o JOIN sys.schemas s ON s.schema_id = o.schema_id \
                     LEFT JOIN sys.parameters p ON p.object_id = o.object_id AND p.parameter_id > 0 \
                     WHERE o.type IN ('P', 'FN', 'IF', 'TF') AND o.is_ms_shipped = 0 AND {filtro} ORDER BY s.name, o.name, p.parameter_id"
                ))
                .await?;
            let mut rutinas: Vec<dbcontroler_sql::catalogo::RutinaCat> = Vec::new();
            let mut firmas: Vec<Vec<String>> = Vec::new();
            for f in filas {
                if rutinas.last().is_none_or(|r| r.esquema.as_deref() != Some(&f.s(0)) || r.nombre != f.s(1)) {
                    rutinas.push(dbcontroler_sql::catalogo::RutinaCat { esquema: f.o(0), nombre: f.s(1), es_funcion: f.s(2) != "P", firma: String::new() });
                    firmas.push(vec![]);
                }
                if let Some(p) = f.o(3) {
                    let tipo = tipo_completo(&f.s(4), f.n(5).unwrap_or(0), f.n(6).unwrap_or(0), f.n(7).unwrap_or(0));
                    firmas.last_mut().expect("recién añadida").push(format!("{p} {tipo}"));
                }
            }
            for (r, f) in rutinas.iter_mut().zip(firmas) {
                r.firma = format!("({})", f.join(", "));
            }
            let del_usuario = self.texto_unico("SELECT SCHEMA_NAME()").await?;
            let defecto = match ambito {
                Ambito::Esquema { esquema, .. } => Some(esquema.clone()),
                _ => del_usuario.clone(),
            };
            // Un nombre sin esquema se busca en el esquema del usuario y
            // después en dbo.
            let mut ruta_busqueda: Vec<String> = del_usuario.into_iter().collect();
            if !ruta_busqueda.iter().any(|e| e.eq_ignore_ascii_case("dbo")) {
                ruta_busqueda.push("dbo".into());
            }
            Ok(Catalogo {
                dialecto: Dialecto::SqlServer,
                base: self.info.as_ref().and_then(|i| i.base_actual.clone()),
                esquema_por_defecto: defecto,
                ruta_busqueda,
                esquemas,
                tablas,
                rutinas,
            })
        }
        .await;
        self.volver(anterior).await;
        r
    }

    async fn contar_filas(&mut self, objeto: &RefObjeto, control: &Control) -> Result<u64> {
        let d = Dialecto::SqlServer;
        let mut tabla = format!("{}.{}", d.citar(objeto.esquema.as_deref().unwrap_or("dbo")), d.citar(&objeto.nombre));
        if let Some(b) = &objeto.base {
            tabla = format!("{}.{tabla}", d.citar(b));
        }
        let sql = format!("SELECT COUNT_BIG(*) FROM {tabla}");
        let r = {
            let consulta = self.textos(&sql);
            tokio::select! {
                r = consulta => Some(r),
                _ = control.cancelacion.esperar() => None,
            }
        };
        match r {
            Some(r) => Ok(r?.first().and_then(|f| f.u(0)).unwrap_or(0)),
            None => {
                let _ = self.cancelador.cancelar().await;
                self.reconectar().await?;
                Err(Error::Cancelado)
            }
        }
    }

    async fn plan(&mut self, sql: &str, analizar: bool) -> Result<Plan> {
        let sql = sql.trim().trim_end_matches(';');
        let xml = if analizar {
            let modifica = !crate::sentencias::es_lectura(crate::sentencias::clasificar_seguro(Dialecto::SqlServer, sql));
            let propia = modifica && !self.en_transaccion;
            if modifica {
                self.simple(if propia { "BEGIN TRANSACTION" } else { "SAVE TRANSACTION dbcontroler_plan" }).await?;
            }
            self.simple("SET STATISTICS XML ON").await?;
            let r = async {
                let flujo = self.cliente.simple_query(sql).await.map_err(error_tds)?;
                let conjuntos = flujo.into_results().await.map_err(error_tds)?;
                // El plan real llega como último conjunto (una celda XML).
                Ok::<_, Error>(conjuntos.into_iter().rev().find_map(|c| {
                    let f = c.into_iter().next()?;
                    let nombre = f.columns().first()?.name().to_string();
                    nombre.contains("Showplan").then(|| f.into_iter().next().and_then(|d| texto_tds(&d))).flatten()
                }))
            }
            .await;
            let _ = self.simple("SET STATISTICS XML OFF").await;
            if modifica {
                let _ = self.simple(if propia { "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION" } else { "ROLLBACK TRANSACTION dbcontroler_plan" }).await;
            }
            r?
        } else {
            self.simple("SET SHOWPLAN_XML ON").await?;
            let r = self.texto_unico(sql).await;
            let _ = self.simple("SET SHOWPLAN_XML OFF").await;
            r?
        };
        let xml = xml.ok_or_else(|| Error::Formato("SQL Server no devolvió el plan".into()))?;
        crate::plan::desde_sqlserver_xml(&xml)
    }

    async fn aplicar(&mut self, lote: &LoteCambios) -> Result<ResultadoCambios> {
        comun::aplicar_lote(self, lote).await
    }

    async fn viva(&mut self) -> bool {
        matches!(tokio::time::timeout(Duration::from_secs(5), self.textos("SELECT 1")).await, Ok(Ok(_)))
    }

    async fn cerrar(mut self: Box<Self>) -> Result<()> {
        if self.en_transaccion {
            let _ = self.simple("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION").await;
        }
        self.cliente.close().await.map_err(error_tds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::introspeccion::ObjetoResumen;
    use std::borrow::Cow;

    #[test]
    fn conversion_de_tipos() {
        use ColumnData as D;
        assert_eq!(valor_tds(&D::I32(Some(7)), 0), Valor::Entero(7));
        assert_eq!(valor_tds(&D::U8(Some(255)), 0), Valor::Entero(255));
        assert_eq!(valor_tds(&D::I64(None), 0), Valor::Nulo);
        assert_eq!(valor_tds(&D::Bit(Some(true)), 0), Valor::Booleano(true));
        assert_eq!(valor_tds(&D::F64(Some(1.5)), 0), Valor::Real(1.5));
        // money: 922337203685.4775 (entero escalado 9223372036854775) llega
        // como f64 y vuelve a su decimal exacto.
        assert_eq!(dinero_tds(&D::F64(Some(9_223_372_036_854_775.0 / 1e4))), Valor::Decimal("922337203685.4775".into()));
        assert_eq!(dinero_tds(&D::F64(Some(-0.1))), Valor::Decimal("-0.1000".into()));
        assert_eq!(con_recuento("DELETE FROM t WHERE id = @P1;"), "SET NOCOUNT ON; DELETE FROM t WHERE id = @P1; SELECT @@ROWCOUNT AS filas");
        assert_eq!(valor_tds(&D::String(Some(Cow::Borrowed("ñandú"))), 0), Valor::Texto("ñandú".into()));
        assert!(matches!(valor_tds(&D::String(Some(Cow::Owned("x".repeat(100)))), 10), Valor::Recortado(_)));
        assert_eq!(valor_tds(&D::Binary(Some(Cow::Borrowed(&[0xCA, 0xFE]))), 0), Valor::Binario(vec![0xCA, 0xFE]));
        let u: uuid::Uuid = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11".parse().unwrap();
        assert_eq!(valor_tds(&D::Guid(Some(u)), 0), Valor::Uuid(u));
        let n = tiberius::numeric::Numeric::new_with_scale(-123456789012345678901234567890123456, 10);
        assert_eq!(valor_tds(&D::Numeric(Some(n)), 0), Valor::Decimal("-12345678901234567890123456.7890123456".into()));
        assert_eq!(numeric_texto(tiberius::numeric::Numeric::new_with_scale(5, 3)), "0.005");
        assert_eq!(numeric_texto(tiberius::numeric::Numeric::new_with_scale(-5, 2)), "-0.05");
        assert_eq!(numeric_texto(tiberius::numeric::Numeric::new_with_scale(1200, 0)), "1200");
        // Fechas: ida y vuelta por la representación de TDS.
        use tiberius::IntoSql;
        let dt = chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap().and_hms_micro_opt(10, 20, 30, 123_456).unwrap();
        assert_eq!(valor_tds(&dt.into_sql(), 0), Valor::FechaHora(dt));
        let f = chrono::NaiveDate::from_ymd_opt(1605, 1, 16).unwrap();
        assert_eq!(valor_tds(&f.into_sql(), 0), Valor::Fecha(f));
        let h = chrono::NaiveTime::from_hms_opt(23, 59, 1).unwrap();
        assert_eq!(valor_tds(&h.into_sql(), 0), Valor::Hora(h));
        let z = chrono::DateTime::parse_from_rfc3339("2026-11-30T10:20:30+02:00").unwrap();
        assert_eq!(valor_tds(&z.into_sql(), 0), Valor::FechaHoraZona(z));
        assert_eq!(numeric_de("-12.50").map(numeric_texto).as_deref(), Some("-12.50"));
        assert!(numeric_de(&"9".repeat(40)).is_none());
    }

    #[test]
    fn nombres_de_tipos() {
        assert_eq!(tipo_columna(ColumnType::NVarchar), ("nvarchar", TipoLogico::Texto));
        assert_eq!(tipo_columna(ColumnType::DatetimeOffsetn), ("datetimeoffset", TipoLogico::FechaHoraZona));
        assert_eq!(tipo_columna(ColumnType::Money), ("money", TipoLogico::Decimal));
        assert_eq!(tipo_completo("nvarchar", 100, 0, 0), "nvarchar(50)");
        assert_eq!(tipo_completo("varbinary", -1, 0, 0), "varbinary(max)");
        assert_eq!(tipo_completo("decimal", 9, 10, 2), "decimal(10,2)");
        assert_eq!(tipo_completo("datetime2", 8, 27, 7), "datetime2");
        assert_eq!(tipo_completo("datetime2", 6, 19, 0), "datetime2(0)");
        assert_eq!(tipo_logico("uniqueidentifier"), TipoLogico::Uuid);
        assert_eq!(tipo_logico("smallmoney"), TipoLogico::Decimal);
    }

    #[test]
    fn generacion_de_sql() {
        let s = sql_objetos(&Ambito::Esquema { base: None, esquema: "ventas".into() }, &[TipoObjeto::Tabla, TipoObjeto::Funcion]);
        assert!(s.contains("IN ('U','FN','IF','TF','FS','FT')"), "{s}");
        assert!(s.contains("s.name = 'ventas'"));
        let s = sql_objetos(&Ambito::Servidor, &[]);
        assert!(s.contains("'SN'") && s.contains("NOT IN ('sys', 'INFORMATION_SCHEMA')"));
        let s = sql_objetos(&Ambito::Esquema { base: None, esquema: "o'brien".into() }, &[TipoObjeto::Indice]);
        assert!(s.contains("IN ('')") && s.contains("'o''brien'"));
        assert_eq!(accion("SET_NULL").as_deref(), Some("SET NULL"));
        assert_eq!(accion("NO_ACTION"), None);
        // Edición: OUTPUT en vez de RETURNING.
        use crate::edicion::{CambioFila, LoteCambios, preparar};
        let lote = LoteCambios {
            tabla: RefTabla::new(Some("dbo"), "libros"),
            clave: vec!["id".into()],
            cambios: vec![CambioFila::Actualizar {
                clave: vec![("id".into(), Valor::Entero(1))],
                cambios: vec![("titulo".into(), Valor::Texto("Niebla".into()))],
                originales: vec![],
            }],
            comprobar_originales: false,
            devolver_filas: false,
        };
        let p = preparar(Dialecto::SqlServer, &lote).unwrap();
        let tabla = RefTabla::new(Some("dbo"), "libros").sql(Dialecto::SqlServer);
        assert_eq!(p[0].sql, format!("UPDATE {tabla} SET [titulo] = @P1 WHERE [id] = @P2"));
    }

    #[test]
    fn ddl_reconstruido() {
        let col = |n: &str, t: &str, nulable: bool| ColumnaTabla {
            posicion: 1,
            nombre: n.into(),
            tipo_servidor: t.into(),
            tipo: tipo_logico(t),
            nulable,
            defecto: None,
            autoincremento: false,
            generada: None,
            comentario: None,
            intercalacion: None,
            longitud: None,
            precision: None,
            escala: None,
        };
        let mut precio = col("precio", "decimal(8,2)", true);
        precio.defecto = Some("((0))".into());
        let mut doble = col("doble", "int", true);
        doble.generada = Some("([paginas]*(2))".into());
        let objeto = RefObjeto { base: None, esquema: Some("dbo".into()), nombre: "libros".into(), tipo: TipoObjeto::Tabla };
        let det = DetalleTabla {
            resumen: ObjetoResumen { objeto: objeto.clone(), comentario: None, filas_aprox: None, tamano_bytes: None, creado: None, modificado: None, tabla: None },
            columnas: vec![col("id", "int", false), col("titulo", "nvarchar(200)", false), precio, col("paginas", "int", true), doble],
            clave_primaria: Some(ClavePrimaria { nombre: Some("PK_libros".into()), columnas: vec!["id".into()] }),
            foraneas: vec![ClaveForanea {
                nombre: Some("FK_autor".into()),
                tabla: objeto.clone(),
                columnas: vec!["autor_id".into()],
                destino: RefObjeto { nombre: "autores".into(), ..objeto.clone() },
                columnas_destino: vec!["id".into()],
                al_borrar: Some("CASCADE".into()),
                al_actualizar: None,
            }],
            referenciada_por: vec![],
            indices: vec![
                Indice {
                    nombre: "PK_libros".into(),
                    columnas: vec![ColumnaIndice { expresion: "id".into(), descendente: false }],
                    incluidas: vec![],
                    unico: true,
                    primario: true,
                    metodo: Some("CLUSTERED".into()),
                    condicion: None,
                    tamano_bytes: None,
                },
                Indice {
                    nombre: "IX_titulo".into(),
                    columnas: vec![ColumnaIndice { expresion: "titulo".into(), descendente: true }],
                    incluidas: vec!["precio".into()],
                    unico: false,
                    primario: false,
                    metodo: Some("NONCLUSTERED".into()),
                    condicion: Some("([precio]>(0))".into()),
                    tamano_bytes: None,
                },
            ],
            restricciones: vec![Restriccion { nombre: Some("CK_precio".into()), tipo: TipoRestriccion::Comprobacion, columnas: vec![], expresion: Some("([precio]>=(0))".into()) }],
            disparadores: vec![],
            definicion_vista: None,
            opciones: vec![],
        };
        let s = ddl_tabla(&det, &[("id".into(), "1".into(), "1".into())], &["doble".into()]);
        assert!(s.starts_with("CREATE TABLE [dbo].[libros] (\n    [id] int IDENTITY(1,1) NOT NULL,\n    [titulo] nvarchar(200) NOT NULL,\n    [precio] decimal(8,2) NULL DEFAULT ((0)),"), "{s}");
        assert!(s.contains("    [doble] AS ([paginas]*(2)) PERSISTED,"));
        assert!(s.contains("CONSTRAINT [PK_libros] PRIMARY KEY CLUSTERED ([id])"));
        assert!(s.contains("CONSTRAINT [CK_precio] CHECK ([precio]>=(0))"));
        assert!(s.contains("CONSTRAINT [FK_autor] FOREIGN KEY ([autor_id]) REFERENCES [dbo].[autores] ([id]) ON DELETE CASCADE"));
        assert!(s.contains("CREATE NONCLUSTERED INDEX [IX_titulo] ON [dbo].[libros] ([titulo] DESC) INCLUDE ([precio]) WHERE ([precio]>(0));\nGO\n"));
    }
}
