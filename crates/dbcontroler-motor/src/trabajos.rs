//! Trabajos largos de la fachada: exportar, importar, volcar y restaurar.
//!
//! Cada uno recibe una sesión (normalmente una conexión aparte, para no
//! bloquear el editor ni el árbol), un canal de progreso y una
//! cancelación. Las filas van en streaming: nada se carga entero en
//! memoria.

use std::collections::HashMap;
use std::path::PathBuf;

use dbcontroler_sql::{Dialecto, RefTabla};

use crate::controlador::Sesion;
use crate::edicion::{CambioFila, LoteCambios};
use crate::ejecucion::{Cancelacion, Control, Cupo, EventoEjecucion, OrigenPeticion, Peticion};
use crate::fachada::{OrigenExportacion, Progreso};
use crate::introspeccion::{Ambito, RefObjeto, TipoObjeto};
use crate::transferencia::{self, AlFallarFila, ArchivoAtomico, CodificacionBinario, InformeImportacion, OpcionesExportacion, PlanImportacion};
use crate::valor::{TipoLogico, Valor};
use crate::volcado::{InformeVolcado, OpcionesRestauracion, OpcionesVolcado};
use crate::{Error, Result};

/// Canal de progreso (se ignora si la interfaz no lo lee).
pub(crate) type Avance = async_channel::Sender<Progreso>;

fn avisar(p: &Avance, fase: &str, hecho: u64, total: Option<u64>, detalle: Option<String>) {
    let _ = p.try_send(Progreso { fase: fase.into(), hecho, total, detalle });
}

/// Petición interna sin recortes, sin cupo y sin historial.
fn peticion_interna(sql: String, dividir: bool) -> Peticion {
    let mut p = Peticion::new(sql);
    p.dividir = dividir;
    p.max_bytes_celda = 0;
    p.origen = OrigenPeticion::Interna;
    p
}

/// Ejecuta `peticion` y llama a `al_evento` con cada evento mientras
/// llegan. Devuelve el resumen.
async fn recorrer<F>(
    s: &mut dyn Sesion,
    peticion: &Peticion,
    control: &Control,
    mut al_evento: F,
) -> Result<crate::ejecucion::ResumenEjecucion>
where
    F: FnMut(EventoEjecucion) -> Result<()>,
{
    let (tx, rx) = async_channel::bounded(8);
    let ejecutar = async move {
        let r = s.ejecutar(peticion, &tx, control).await;
        drop(tx);
        r
    };
    let consumir = async {
        let mut error = None;
        while let Ok(e) = rx.recv().await {
            if error.is_some() {
                continue;
            }
            if let Err(e) = al_evento(e) {
                control.cancelacion.cancelar();
                error = Some(e);
            }
        }
        error
    };
    let (r, error) = futures::join!(ejecutar, consumir);
    if let Some(e) = error {
        return Err(e);
    }
    r
}

/// Primer error de un resumen, como error del motor.
fn primer_error(r: &crate::ejecucion::ResumenEjecucion) -> Option<Error> {
    r.sentencias.iter().find_map(|s| s.error.clone()).map(Error::Servidor)
}

/// Nombre calificado de un objeto para el SQL que se ejecuta ahora: con la
/// base en SQL Server (`CONTABILIDAD.dbo.X`), para leer el objeto elegido y no
/// otro del mismo nombre de la base de la sesión.
pub(crate) fn nombre_sql(d: Dialecto, o: &RefObjeto) -> String {
    o.ref_tabla().sql(d)
}

/// Nombre de un objeto en el SQL que se escribe en un archivo (volcado) y
/// se ejecutará después en la base que se elija: sin la base, y en MySQL,
/// MariaDB y SQLite sin el esquema (que allí es la base o la base adjunta),
/// igual que el DDL que dan sus servidores (`SHOW CREATE TABLE`,
/// `sqlite_schema`).
pub(crate) fn nombre_archivo(d: Dialecto, o: &RefObjeto) -> String {
    match d {
        Dialecto::MySql | Dialecto::MariaDb | Dialecto::Sqlite => d.citar_si_hace_falta(&o.nombre),
        Dialecto::Postgres | Dialecto::SqlServer => o.ref_tabla().sin_base().sql(d),
    }
}

/// Clave de una tabla dentro de un volcado: esquema y nombre (dos tablas
/// con el mismo nombre en esquemas distintos no se confunden).
fn clave(o: &RefObjeto) -> (Option<String>, String) {
    (o.esquema.clone(), o.nombre.clone())
}

// ───────────────────────────── Exportar ─────────────────────────────

pub(crate) async fn exportar(
    s: &mut dyn Sesion,
    origen: OrigenExportacion,
    mut opciones: OpcionesExportacion,
    destino: PathBuf,
    progreso: Avance,
    cancelacion: Cancelacion,
) -> Result<u64> {
    let d = s.dialecto();
    let sql = match &origen {
        OrigenExportacion::Consulta(q) => q.clone(),
        OrigenExportacion::Tabla(t) => {
            if opciones.tabla_insert.is_none() {
                // El INSERT del archivo, sin la base: se ejecutará en otra.
                opciones.tabla_insert = Some(t.ref_tabla().sin_base());
            }
            format!("SELECT * FROM {}", nombre_sql(d, t))
        }
    };
    let peticion = peticion_interna(sql, matches!(origen, OrigenExportacion::Consulta(_)));
    let control = Control { cancelacion: cancelacion.clone(), cupo: Cupo::ilimitado() };
    let mut escritor = None;
    let mut primer_conjunto = None;
    let mut filas = 0u64;
    avisar(&progreso, "Exportando filas", 0, None, Some(destino.display().to_string()));
    let resumen = recorrer(s, &peticion, &control, |e| {
        match e {
            EventoEjecucion::Columnas { conjunto, columnas, .. } if primer_conjunto.is_none() => {
                primer_conjunto = Some(conjunto);
                let mut w = transferencia::escritor_archivo(&destino, &opciones)?;
                w.empezar(&columnas)?;
                escritor = Some(w);
            }
            EventoEjecucion::Filas { conjunto, filas: lote } if Some(conjunto) == primer_conjunto => {
                if let Some(w) = escritor.as_mut() {
                    w.escribir(&lote)?;
                    filas += lote.len() as u64;
                    avisar(&progreso, "Exportando filas", filas, None, None);
                }
            }
            _ => {}
        }
        Ok(())
    })
    .await?;
    if resumen.cancelada || cancelacion.cancelada() {
        return Err(Error::Cancelado);
    }
    if let Some(e) = primer_error(&resumen) {
        return Err(e);
    }
    match escritor {
        Some(w) => w.terminar()?,
        None => return Err(Error::Formato("la consulta no devuelve filas que exportar".into())),
    }
    avisar(&progreso, "Terminado", filas, Some(filas), None);
    Ok(filas)
}

// ───────────────────────────── Importar ─────────────────────────────

/// Convierte el valor leído del archivo al tipo de la columna destino.
#[cfg(test)]
fn convertir(v: Valor, tipo: Option<TipoLogico>) -> std::result::Result<Valor, String> {
    convertir_con(v, tipo, CodificacionBinario::Base64)
}

/// Bytes de un binario escrito como texto al exportar.
fn binario_desde_texto(t: &str, codificacion: CodificacionBinario) -> std::result::Result<Valor, String> {
    let t = t.trim();
    if t.starts_with("0x") || t.starts_with("0X") || t.starts_with("\\x") {
        return Valor::desde_texto(t, TipoLogico::Binario);
    }
    match codificacion {
        CodificacionBinario::Base64 => {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(t)
                .map(Valor::Binario)
                .map_err(|_| format!("«{}» no es base64 válido", t.chars().take(40).collect::<String>()))
        }
        CodificacionBinario::Hex => {
            crate::valor::desde_hex(t).map(Valor::Binario).ok_or_else(|| format!("«{}» no es hexadecimal válido", t.chars().take(40).collect::<String>()))
        }
    }
}

fn convertir_con(v: Valor, tipo: Option<TipoLogico>, codificacion: CodificacionBinario) -> std::result::Result<Valor, String> {
    let Some(tipo) = tipo else { return Ok(v) };
    match v {
        Valor::Nulo => Ok(Valor::Nulo),
        Valor::Texto(t) if tipo == TipoLogico::Binario && !t.is_empty() => binario_desde_texto(&t, codificacion),
        Valor::Texto(t) => {
            if tipo == TipoLogico::Texto {
                Ok(Valor::Texto(t))
            } else if t.is_empty() {
                Ok(Valor::Nulo)
            } else {
                Valor::desde_texto(&t, tipo)
            }
        }
        Valor::Real(x) if tipo == TipoLogico::Entero && x.fract() == 0.0 && x.abs() < 9.0e15 => Ok(Valor::Entero(x as i64)),
        Valor::Real(x) if tipo == TipoLogico::Decimal => Ok(Valor::Decimal(x.to_string())),
        Valor::Entero(n) if tipo == TipoLogico::Decimal => Ok(Valor::Decimal(n.to_string())),
        Valor::Entero(n) if tipo == TipoLogico::Real => Ok(Valor::Real(n as f64)),
        Valor::Entero(n) if tipo == TipoLogico::Booleano => Ok(Valor::Booleano(n != 0)),
        otro if tipo == TipoLogico::Texto => Ok(Valor::Texto(otro.mostrar())),
        otro => Ok(otro),
    }
}

pub(crate) async fn importar(
    s: &mut dyn Sesion,
    plan: PlanImportacion,
    progreso: Avance,
    cancelacion: Cancelacion,
) -> Result<InformeImportacion> {
    let d = s.dialecto();
    let tabla_sql = plan.destino.sql(d);
    let control = Control { cancelacion: cancelacion.clone(), cupo: Cupo::ilimitado() };
    if let Some(def) = &plan.crear {
        avisar(&progreso, "Creando la tabla", 0, None, Some(tabla_sql.clone()));
        let script = std::panic::catch_unwind(|| dbcontroler_sql::ddl::crear_tabla(d, def))
            .map_err(|_| Error::Interno("no se pudo generar el CREATE TABLE".into()))??;
        for sql in script.sentencias {
            let r = recorrer(s, &peticion_interna(sql, false), &control, |_| Ok(())).await?;
            if let Some(e) = primer_error(&r) {
                return Err(e);
            }
        }
    }
    let objeto = RefObjeto {
        base: plan.destino.base.clone(),
        esquema: plan.destino.esquema.clone(),
        nombre: plan.destino.nombre.clone(),
        tipo: TipoObjeto::Tabla,
    };
    let detalle = s.detalle_tabla(&objeto).await?;
    let tipos: HashMap<String, TipoLogico> = detalle.columnas.iter().map(|c| (c.nombre.clone(), c.tipo)).collect();
    let mut lector = transferencia::lector(&plan.archivo, &plan.opciones)?;
    let propia = !s.en_transaccion();
    if propia {
        s.empezar(None).await?;
    }
    let resultado = importar_filas(s, &plan, &tipos, lector.as_mut(), &progreso, &cancelacion, &tabla_sql).await;
    match resultado {
        Ok(informe) => {
            if propia {
                s.confirmar().await?;
            }
            avisar(&progreso, "Terminado", informe.leidas, Some(informe.leidas), None);
            Ok(informe)
        }
        Err(e) => {
            if propia {
                let _ = s.deshacer().await;
            }
            Err(e)
        }
    }
}

async fn importar_filas(
    s: &mut dyn Sesion,
    plan: &PlanImportacion,
    tipos: &HashMap<String, TipoLogico>,
    lector: &mut dyn transferencia::LectorFilas,
    progreso: &Avance,
    cancelacion: &Cancelacion,
    tabla_sql: &str,
) -> Result<InformeImportacion> {
    let mut informe = InformeImportacion { leidas: 0, insertadas: 0, saltadas: Vec::new() };
    if plan.vaciar {
        avisar(progreso, "Vaciando la tabla", 0, None, None);
        let control = Control { cancelacion: cancelacion.clone(), cupo: Cupo::ilimitado() };
        let r = recorrer(s, &peticion_interna(format!("DELETE FROM {tabla_sql}"), false), &control, |_| Ok(())).await?;
        if let Some(e) = primer_error(&r) {
            return Err(e);
        }
    }
    // Primera fila de datos del archivo (para numerar en el informe).
    let cabecera = u64::from(plan.opciones.formato == transferencia::Formato::Csv && plan.opciones.csv.cabecera);
    let base = plan.opciones.saltar as u64 + cabecera;
    let lote_max = plan.filas_por_lote.max(1);
    loop {
        if cancelacion.cancelada() {
            return Err(Error::Cancelado);
        }
        let Some(filas) = lector.siguiente(lote_max)? else { break };
        let mut cambios = Vec::with_capacity(filas.len());
        let mut numeros = Vec::with_capacity(filas.len());
        for fila in filas {
            informe.leidas += 1;
            let numero = base + informe.leidas;
            let mut valores = Vec::new();
            let mut fallo = None;
            for (columna, origen) in &plan.correspondencias {
                let Some(i) = origen else { continue };
                let v = fila.get(*i).cloned().unwrap_or(Valor::Nulo);
                match convertir_con(v, tipos.get(columna).copied(), plan.opciones.binario) {
                    Ok(v) => valores.push((columna.clone(), v)),
                    Err(m) => {
                        fallo = Some(format!("columna «{columna}»: {m}"));
                        break;
                    }
                }
            }
            match fallo {
                Some(m) if plan.al_fallar == AlFallarFila::Saltar => informe.saltadas.push((numero, m)),
                Some(m) => return Err(Error::Formato(format!("fila {numero}: {m}"))),
                None => {
                    cambios.push(CambioFila::Insertar { valores });
                    numeros.push(numero);
                }
            }
        }
        if cambios.is_empty() {
            continue;
        }
        let lote = LoteCambios {
            tabla: plan.destino.clone(),
            clave: vec![],
            cambios,
            comprobar_originales: false,
            devolver_filas: false,
        };
        match s.aplicar(&lote).await {
            Ok(r) => informe.insertadas += r.insertadas,
            Err(e) if plan.al_fallar == AlFallarFila::Saltar && !e.es_de_conexion() => {
                // Se repite fila a fila para saber cuál falla.
                for (cambio, numero) in lote.cambios.into_iter().zip(numeros) {
                    let uno = LoteCambios { cambios: vec![cambio], ..lote_vacio(&plan.destino) };
                    match s.aplicar(&uno).await {
                        Ok(r) => informe.insertadas += r.insertadas,
                        Err(e) if e.es_de_conexion() => return Err(e),
                        Err(e) => informe.saltadas.push((numero, e.to_string())),
                    }
                }
            }
            Err(e) => return Err(e),
        }
        avisar(progreso, "Insertando filas", informe.leidas, None, None);
    }
    Ok(informe)
}

fn lote_vacio(t: &RefTabla) -> LoteCambios {
    LoteCambios { tabla: t.clone(), clave: vec![], cambios: vec![], comprobar_originales: false, devolver_filas: false }
}

// ───────────────────────────── Volcar ─────────────────────────────

/// Ordena las tablas para que cada una vaya después de las que referencia
/// (por esquema y nombre).
fn orden_por_dependencias(tablas: Vec<(RefObjeto, Vec<(Option<String>, String)>)>) -> Vec<RefObjeto> {
    let mut pendientes = tablas;
    let mut r: Vec<RefObjeto> = Vec::new();
    while !pendientes.is_empty() {
        let hechos: Vec<(Option<String>, String)> = r.iter().map(clave).collect();
        let nombres: Vec<(Option<String>, String)> = pendientes.iter().map(|(o, _)| clave(o)).collect();
        let listo = pendientes
            .iter()
            .position(|(o, deps)| deps.iter().all(|d| *d == clave(o) || hechos.contains(d) || !nombres.contains(d)));
        // Ciclo: se toma la primera y se sigue.
        let i = listo.unwrap_or(0);
        r.push(pendientes.remove(i).0);
    }
    r
}

pub(crate) async fn volcar(
    s: &mut dyn Sesion,
    opciones: OpcionesVolcado,
    progreso: Avance,
    cancelacion: Cancelacion,
) -> Result<InformeVolcado> {
    use std::io::Write;
    let d = s.dialecto();
    let info = s.info().await?;
    let objetos = if opciones.objetos.is_empty() {
        // Todo: en SQL Server y PostgreSQL, todos los esquemas de la base de
        // la sesión; en MySQL y MariaDB, la base actual; en SQLite, main.
        let ambito = match (d, info.base_actual.clone(), info.esquema_actual.clone()) {
            (Dialecto::SqlServer | Dialecto::Postgres, Some(base), _) => Ambito::Base(base),
            (_, base, Some(esquema)) => Ambito::Esquema { base, esquema },
            _ => Ambito::Servidor,
        };
        s.objetos(&ambito, &[TipoObjeto::Tabla, TipoObjeto::Vista]).await?.into_iter().map(|o| o.objeto).collect()
    } else {
        opciones.objetos.clone()
    };
    let (tablas, vistas): (Vec<RefObjeto>, Vec<RefObjeto>) = objetos.into_iter().partition(|o| o.tipo == TipoObjeto::Tabla);
    let mut con_deps = Vec::new();
    // Columnas que se pueden insertar (las generadas no) de cada tabla.
    let mut insertables: HashMap<(Option<String>, String), Vec<String>> = HashMap::new();
    // Tablas con columna IDENTITY (SQL Server).
    let mut con_identidad: Vec<(Option<String>, String)> = Vec::new();
    for t in tablas {
        let deps = match s.detalle_tabla(&t).await {
            Ok(det) => {
                if det.columnas.iter().any(|c| c.autoincremento) {
                    con_identidad.push(clave(&t));
                }
                insertables.insert(clave(&t), det.columnas.iter().filter(|c| c.generada.is_none()).map(|c| c.nombre.clone()).collect());
                det.foraneas.iter().map(|f| (f.destino.esquema.clone().or_else(|| t.esquema.clone()), f.destino.nombre.clone())).collect()
            }
            Err(_) => vec![],
        };
        con_deps.push((t, deps));
    }
    let tablas = orden_por_dependencias(con_deps);
    let total = (tablas.len() + vistas.len()) as u64;
    let mut informe = InformeVolcado::default();
    let mut archivo = ArchivoAtomico::crear(&opciones.destino)?;
    writeln!(
        archivo,
        "-- Volcado de DBcontroler {}\n-- Motor: {}\n-- Fecha: {}\n",
        crate::VERSION,
        info.version_texto,
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    )?;
    let (empezar, terminar) = match d {
        Dialecto::MySql | Dialecto::MariaDb => ("SET FOREIGN_KEY_CHECKS = 0;\nSTART TRANSACTION;\n", "COMMIT;\nSET FOREIGN_KEY_CHECKS = 1;\n"),
        Dialecto::SqlServer => ("BEGIN TRANSACTION;\nGO\n", "COMMIT TRANSACTION;\nGO\n"),
        Dialecto::Sqlite => ("PRAGMA foreign_keys = OFF;\nBEGIN;\n", "COMMIT;\nPRAGMA foreign_keys = ON;\n"),
        Dialecto::Postgres => ("BEGIN;\n", "COMMIT;\n"),
    };
    // MySQL y MariaDB: los TIMESTAMP se leen y se escriben en UTC (como
    // mysqldump) y los textos con la barra invertida escapada, sea cual sea
    // el sql_mode de la sesión que restaure.
    let mut zona_anterior: Option<String> = None;
    if matches!(d, Dialecto::MySql | Dialecto::MariaDb) {
        zona_anterior = valor_unico(s, "SELECT @@session.time_zone").await?;
        ejecutar_interna(s, "SET time_zone = '+00:00'").await?;
        archivo.write_all(
            b"SET NAMES utf8mb4;\nSET time_zone = '+00:00';\nSET SESSION sql_mode = REPLACE(@@SESSION.sql_mode, 'NO_BACKSLASH_ESCAPES', '');\n",
        )?;
    }
    let r = volcar_objetos(s, &opciones, &progreso, &cancelacion, &mut archivo, &tablas, &vistas, &insertables, &con_identidad, empezar, terminar, total, &mut informe).await;
    if let Some(z) = zona_anterior {
        let _ = ejecutar_interna(s, &format!("SET time_zone = {}", d.literal_texto(&z))).await;
    }
    r?;
    informe.bytes = archivo.escritos();
    archivo.terminar()?;
    avisar(&progreso, "Terminado", total, Some(total), None);
    Ok(informe)
}

/// Ejecuta una sentencia interna sin resultados.
async fn ejecutar_interna(s: &mut dyn Sesion, sql: &str) -> Result<()> {
    let control = Control { cancelacion: Cancelacion::default(), cupo: Cupo::ilimitado() };
    let r = recorrer(s, &peticion_interna(sql.to_string(), false), &control, |_| Ok(())).await?;
    match primer_error(&r) {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Filas de una consulta interna.
async fn filas_internas(s: &mut dyn Sesion, sql: &str) -> Result<Vec<Vec<Valor>>> {
    let control = Control { cancelacion: Cancelacion::default(), cupo: Cupo::ilimitado() };
    let mut filas = Vec::new();
    let r = recorrer(s, &peticion_interna(sql.to_string(), false), &control, |e| {
        if let EventoEjecucion::Filas { filas: lote, .. } = e {
            filas.extend(lote.into_iter().map(|f| f.into_vec()));
        }
        Ok(())
    })
    .await?;
    match primer_error(&r) {
        Some(e) => Err(e),
        None => Ok(filas),
    }
}

/// Primer valor de una consulta interna, en texto.
async fn valor_unico(s: &mut dyn Sesion, sql: &str) -> Result<Option<String>> {
    Ok(filas_internas(s, sql).await?.into_iter().next().and_then(|f| f.into_iter().next()).filter(|v| !v.es_nulo()).map(|v| v.mostrar()))
}

/// Secuencia de la que depende una tabla de PostgreSQL (serial, DEFAULT
/// nextval o IDENTITY).
struct SecuenciaPg {
    nombre: String,
    crear: String,
    /// `ALTER SEQUENCE … OWNED BY` si la secuencia es de una columna.
    duena: Option<String>,
    identidad: bool,
    ultimo: Option<String>,
}

async fn secuencias_pg(s: &mut dyn Sesion, tabla: &str) -> Result<Vec<SecuenciaPg>> {
    let t = Dialecto::Postgres.literal_texto(tabla);
    let sql = format!(
        "SELECT c.oid::regclass::text, \
           format('CREATE SEQUENCE IF NOT EXISTS %s AS %s INCREMENT BY %s MINVALUE %s MAXVALUE %s START WITH %s%s', \
             c.oid::regclass, format_type(q.seqtypid, NULL), q.seqincrement, q.seqmin, q.seqmax, q.seqstart, \
             CASE WHEN q.seqcycle THEN ' CYCLE' ELSE '' END), \
           (SELECT format('ALTER SEQUENCE %s OWNED BY %s.%I', c.oid::regclass, a.attrelid::regclass, a.attname) \
              FROM pg_depend o JOIN pg_attribute a ON a.attrelid = o.refobjid AND a.attnum = o.refobjsubid \
              WHERE o.objid = c.oid AND o.classid = 'pg_class'::regclass AND o.deptype = 'a' LIMIT 1), \
           EXISTS (SELECT 1 FROM pg_depend i WHERE i.objid = c.oid AND i.classid = 'pg_class'::regclass AND i.deptype = 'i'), \
           p.last_value::text \
         FROM pg_class c JOIN pg_sequence q ON q.seqrelid = c.oid JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_sequences p ON p.schemaname = n.nspname AND p.sequencename = c.relname \
         WHERE c.oid IN ( \
           SELECT d.refobjid FROM pg_depend d JOIN pg_attrdef ad ON ad.oid = d.objid \
             WHERE d.classid = 'pg_attrdef'::regclass AND d.refclassid = 'pg_class'::regclass AND ad.adrelid = to_regclass({t}) \
           UNION SELECT d.objid FROM pg_depend d \
             WHERE d.classid = 'pg_class'::regclass AND d.refobjid = to_regclass({t}) AND d.deptype IN ('a', 'i')) \
         ORDER BY 1"
    );
    let texto = |v: Option<&Valor>| v.filter(|v| !v.es_nulo()).map(Valor::mostrar);
    Ok(filas_internas(s, &sql)
        .await?
        .into_iter()
        .filter_map(|f| {
            Some(SecuenciaPg {
                nombre: texto(f.first())?,
                crear: texto(f.get(1))?,
                duena: texto(f.get(2)),
                identidad: matches!(f.get(3), Some(Valor::Booleano(true))),
                ultimo: texto(f.get(4)),
            })
        })
        .collect())
}

#[allow(clippy::too_many_arguments)]
async fn volcar_objetos(
    s: &mut dyn Sesion,
    opciones: &OpcionesVolcado,
    progreso: &Avance,
    cancelacion: &Cancelacion,
    archivo: &mut ArchivoAtomico,
    tablas: &[RefObjeto],
    vistas: &[RefObjeto],
    insertables: &HashMap<(Option<String>, String), Vec<String>>,
    con_identidad: &[(Option<String>, String)],
    empezar: &str,
    terminar: &str,
    total: u64,
    informe: &mut InformeVolcado,
) -> Result<()> {
    use std::io::Write;
    let d = s.dialecto();
    let sentencia = |a: &mut ArchivoAtomico, texto: &str, informe: &mut InformeVolcado| -> Result<()> {
        a.write_all(texto.as_bytes())?;
        a.write_all(if texto.ends_with(";\n") || texto.ends_with("\n") { b"" } else { b";\n" })?;
        informe.sentencias += 1;
        Ok(())
    };
    if opciones.transaccion {
        archivo.write_all(empezar.as_bytes())?;
    }
    if opciones.borrar_antes {
        for v in vistas.iter().rev() {
            sentencia(archivo, &format!("DROP VIEW IF EXISTS {}", nombre_archivo(d, v)), informe)?;
        }
        for t in tablas.iter().rev() {
            sentencia(archivo, &format!("DROP TABLE IF EXISTS {}", nombre_archivo(d, t)), informe)?;
        }
        archivo.write_all(b"\n")?;
    }
    let separador = if d == Dialecto::SqlServer { "GO\n" } else { "" };
    for (n, t) in tablas.iter().chain(vistas.iter()).enumerate() {
        if cancelacion.cancelada() {
            return Err(Error::Cancelado);
        }
        avisar(progreso, "Volcando", n as u64, Some(total), Some(t.nombre.clone()));
        let secuencias = if d == Dialecto::Postgres && t.tipo == TipoObjeto::Tabla {
            secuencias_pg(s, &nombre_sql(d, t)).await?
        } else {
            Vec::new()
        };
        if opciones.estructura {
            // Las secuencias de serial y DEFAULT nextval() antes de la tabla
            // (las de IDENTITY las crea la propia tabla).
            for q in secuencias.iter().filter(|q| !q.identidad) {
                sentencia(archivo, &q.crear, informe)?;
            }
            let ddl = s.ddl(t).await?;
            writeln!(archivo, "-- {}", t.nombre)?;
            archivo.write_all(ddl.trim_end().as_bytes())?;
            archivo.write_all(b"\n")?;
            archivo.write_all(separador.as_bytes())?;
            archivo.write_all(b"\n")?;
            informe.sentencias += 1;
            for q in secuencias.iter().filter(|q| !q.identidad) {
                if let Some(o) = &q.duena {
                    sentencia(archivo, o, informe)?;
                }
            }
        }
        if opciones.datos && t.tipo == TipoObjeto::Tabla {
            // Se lee con el nombre completo (la tabla elegida, no otra del
            // mismo nombre de la base de la sesión) y se escribe sin la base.
            let leer = nombre_sql(d, t);
            let tabla = nombre_archivo(d, t);
            let lista = match insertables.get(&clave(t)) {
                Some(c) if !c.is_empty() => c.iter().map(|x| d.citar(x)).collect::<Vec<_>>().join(", "),
                _ => "*".to_string(),
            };
            let peticion = peticion_interna(format!("SELECT {lista} FROM {leer}"), false);
            let control = Control { cancelacion: cancelacion.clone(), cupo: Cupo::ilimitado() };
            let por_insert = opciones.filas_por_insert.clamp(1, if d == Dialecto::SqlServer { 1000 } else { 100_000 });
            // SQL Server: los valores de una columna IDENTITY solo se pueden
            // escribir con IDENTITY_INSERT.
            let identidad = d == Dialecto::SqlServer && con_identidad.contains(&clave(t));
            if identidad {
                writeln!(archivo, "SET IDENTITY_INSERT {tabla} ON;")?;
            }
            let mut cabecera = String::new();
            let mut pendientes: Vec<String> = Vec::new();
            let mut filas = 0u64;
            let mut sentencias = 0u64;
            let mut volcar_pendientes = |a: &mut ArchivoAtomico, cabecera: &str, p: &mut Vec<String>| -> Result<()> {
                if p.is_empty() {
                    return Ok(());
                }
                a.write_all(cabecera.as_bytes())?;
                a.write_all(p.join(",\n  ").as_bytes())?;
                a.write_all(b";\n")?;
                p.clear();
                sentencias += 1;
                Ok(())
            };
            let r = recorrer(s, &peticion, &control, |e| {
                match e {
                    EventoEjecucion::Columnas { columnas, .. } => {
                        let cols: Vec<String> = columnas.iter().map(|c| d.citar(&c.nombre)).collect();
                        cabecera = format!("INSERT INTO {tabla} ({}) VALUES\n  ", cols.join(", "));
                    }
                    EventoEjecucion::Filas { filas: lote, .. } => {
                        for f in lote {
                            let v: Vec<String> = f.iter().map(|x| crate::edicion::literal(d, x)).collect();
                            pendientes.push(format!("({})", v.join(", ")));
                            filas += 1;
                            if pendientes.len() >= por_insert {
                                volcar_pendientes(archivo, &cabecera, &mut pendientes)?;
                            }
                        }
                    }
                    _ => {}
                }
                Ok(())
            })
            .await?;
            volcar_pendientes(archivo, &cabecera, &mut pendientes)?;
            if identidad {
                writeln!(archivo, "SET IDENTITY_INSERT {tabla} OFF;")?;
            }
            // La secuencia sigue donde estaba: el siguiente INSERT no choca
            // con las claves volcadas.
            for q in &secuencias {
                if let Some(u) = &q.ultimo {
                    let lit = d.literal_texto(&q.nombre);
                    sentencia(archivo, &format!("SELECT setval({lit}, {u}, true)"), informe)?;
                }
            }
            if let Some(e) = primer_error(&r) {
                return Err(e);
            }
            if r.cancelada {
                return Err(Error::Cancelado);
            }
            if filas > 0 {
                archivo.write_all(separador.as_bytes())?;
                archivo.write_all(b"\n")?;
            }
            informe.filas += filas;
            informe.sentencias += sentencias;
        }
        informe.objetos += 1;
    }
    if opciones.transaccion {
        archivo.write_all(terminar.as_bytes())?;
    }
    Ok(())
}

// ───────────────────────────── Restaurar ─────────────────────────────

pub(crate) async fn restaurar(
    s: &mut dyn Sesion,
    opciones: OpcionesRestauracion,
    progreso: Avance,
    cancelacion: Cancelacion,
) -> Result<InformeVolcado> {
    let d = s.dialecto();
    let texto = std::fs::read_to_string(&opciones.origen)?;
    let total = texto.len() as u64;
    let lista = crate::sentencias::dividir(d, &texto);
    let mut informe = InformeVolcado { bytes: total, ..Default::default() };
    let propia = opciones.transaccion && !s.en_transaccion();
    if propia {
        s.empezar(None).await?;
    }
    let control = Control { cancelacion: cancelacion.clone(), cupo: Cupo::ilimitado() };
    // En PostgreSQL, un error deja abortada la transacción y el COMMIT final
    // la desharía entera sin avisar: con «continuar si falla», cada sentencia
    // va en su propio punto de guardado.
    let puntos = d == Dialecto::Postgres && opciones.continuar_si_falla && (propia || s.en_transaccion());
    for (i, st) in lista.iter().enumerate() {
        if cancelacion.cancelada() {
            if propia {
                let _ = s.deshacer().await;
            }
            return Err(Error::Cancelado);
        }
        // Las transacciones del propio script se respetan si no se envuelve
        // en una.
        let clase = crate::sentencias::clasificar(d, &st.texto);
        if propia && clase == dbcontroler_sql::validacion::ClaseSentencia::Transaccion {
            continue;
        }
        let mut p = peticion_interna(st.texto.clone(), false);
        p.max_bytes_celda = 1024;
        if puntos {
            ejecutar_interna(s, "SAVEPOINT dbcontroler_restaurar").await?;
        }
        let r = recorrer(s, &p, &control, |_| Ok(())).await?;
        informe.sentencias += 1;
        let error = r.sentencias.iter().find_map(|x| x.error.clone());
        if puntos {
            let sql = if error.is_some() { "ROLLBACK TO SAVEPOINT dbcontroler_restaurar" } else { "RELEASE SAVEPOINT dbcontroler_restaurar" };
            ejecutar_interna(s, sql).await?;
        }
        if let Some(e) = error {
            informe.errores.push((i as u64 + 1, e.mensaje));
            if !opciones.continuar_si_falla {
                if propia {
                    let _ = s.deshacer().await;
                }
                return Ok(informe);
            }
        } else {
            informe.filas += r.sentencias.iter().filter_map(|x| x.afectadas).sum::<u64>();
        }
        avisar(&progreso, "Restaurando", st.rango.end as u64, Some(total), None);
    }
    if propia {
        // Si la transacción quedó abortada, COMMIT la deshace sin error: se
        // comprueba antes para no dar por restaurado lo que no está.
        if d == Dialecto::Postgres && ejecutar_interna(s, "SELECT 1").await.is_err() {
            let _ = s.deshacer().await;
            return Err(Error::Interno("la transacción de la restauración quedó abortada y se ha deshecho: no se ha restaurado nada".into()));
        }
        s.confirmar().await?;
    }
    avisar(&progreso, "Terminado", total, Some(total), None);
    Ok(informe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependencias() {
        let o = |n: &str| RefObjeto { base: None, esquema: None, nombre: n.into(), tipo: TipoObjeto::Tabla };
        let k = |n: &str| (None, n.to_string());
        let r = orden_por_dependencias(vec![
            (o("prestamos"), vec![k("libros"), k("socios")]),
            (o("libros"), vec![k("autores")]),
            (o("socios"), vec![]),
            (o("autores"), vec![k("autores")]),
        ]);
        let n: Vec<&str> = r.iter().map(|x| x.nombre.as_str()).collect();
        assert_eq!(n, vec!["socios", "autores", "libros", "prestamos"]);
        // Mismo nombre en dos esquemas: ventas.clientes no espera a dbo.clientes.
        let e = |esq: &str, n: &str| RefObjeto { base: None, esquema: Some(esq.into()), nombre: n.into(), tipo: TipoObjeto::Tabla };
        let r = orden_por_dependencias(vec![
            (e("dbo", "clientes"), vec![(Some("dbo".into()), "paises".into())]),
            (e("ventas", "clientes"), vec![]),
            (e("dbo", "paises"), vec![]),
        ]);
        let n: Vec<String> = r.iter().map(|x| format!("{}.{}", x.esquema.as_deref().unwrap_or(""), x.nombre)).collect();
        assert_eq!(n, vec!["ventas.clientes", "dbo.paises", "dbo.clientes"]);
        // Nombres para leer (con la base) y para escribir en el archivo.
        let t = RefObjeto { base: Some("CONTABILIDAD".into()), esquema: Some("dbo".into()), nombre: "Cola_Envios".into(), tipo: TipoObjeto::Tabla };
        assert_eq!(nombre_sql(Dialecto::SqlServer, &t), "CONTABILIDAD.dbo.Cola_Envios");
        assert_eq!(nombre_archivo(Dialecto::SqlServer, &t), "dbo.Cola_Envios");
        let m = RefObjeto { base: None, esquema: Some("otra".into()), nombre: "rows".into(), tipo: TipoObjeto::Tabla };
        assert_eq!(nombre_sql(Dialecto::MariaDb, &m), "otra.`rows`");
        assert_eq!(nombre_archivo(Dialecto::MariaDb, &m), "`rows`");
        let a = RefObjeto { base: None, esquema: Some("aux".into()), nombre: "t".into(), tipo: TipoObjeto::Tabla };
        assert_eq!(nombre_sql(Dialecto::Sqlite, &a), "aux.t");
        assert_eq!(nombre_archivo(Dialecto::Sqlite, &a), "t");
        assert_eq!(convertir(Valor::Texto("12".into()), Some(TipoLogico::Entero)), Ok(Valor::Entero(12)));
        assert_eq!(convertir(Valor::Texto(String::new()), Some(TipoLogico::Fecha)), Ok(Valor::Nulo));
        assert!(convertir(Valor::Texto("x".into()), Some(TipoLogico::Entero)).is_err());
        assert_eq!(convertir(Valor::Real(3.0), Some(TipoLogico::Entero)), Ok(Valor::Entero(3)));
        // Los binarios exportados en base64 o hexadecimal vuelven a ser los
        // mismos bytes.
        assert_eq!(convertir(Valor::Texto("yv66vg==".into()), Some(TipoLogico::Binario)), Ok(Valor::Binario(vec![0xCA, 0xFE, 0xBA, 0xBE])));
        assert_eq!(convertir(Valor::Texto("0xCAFE".into()), Some(TipoLogico::Binario)), Ok(Valor::Binario(vec![0xCA, 0xFE])));
        assert_eq!(
            convertir_con(Valor::Texto("cafe".into()), Some(TipoLogico::Binario), CodificacionBinario::Hex),
            Ok(Valor::Binario(vec![0xCA, 0xFE]))
        );
    }
}
