//! Piezas comunes de los controladores.
//!
//! * [`Ejecutor`]: emite los [`EventoEjecucion`] de una petición en el
//!   orden del contrato (lotes, cupo, cancelación, tiempos y resúmenes).
//! * [`Basica`] y [`ejecutar_script`]: el bucle de un script (división,
//!   transacción implícita con `autocommit = false`, qué hacer si falla)
//!   es igual en todos los motores; cada uno solo ejecuta una sentencia.
//! * [`aplicar_lote`]: guardar los cambios de la cuadrícula en una
//!   transacción comprobando las filas afectadas.
//! * [`consumir_sqlx`]: lee el flujo de sqlx (filas y resultados de
//!   sentencia, varios conjuntos) con cancelación y tiempo límite.
//! * Conversión de errores de sqlx y recorte de valores grandes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use dbcontroler_sql::errores::ErrorServidor;
use dbcontroler_sql::lexico::Sentencia;
use dbcontroler_sql::validacion::ClaseSentencia;
use dbcontroler_sql::{Dialecto, Posicion};
use futures::StreamExt;
use futures::stream::BoxStream;

use crate::controlador::CanceladorServidor;
use crate::edicion::{CambioFila, ColumnaValor, LoteCambios, ResultadoCambios};
use crate::ejecucion::{
    AlFallar, Aislamiento, Control, EventoEjecucion, NivelMensaje, Peticion, ResumenEjecucion, ResumenSentencia, Salida,
};
use crate::valor::{Columna, Fila, Recorte, Valor};
use crate::{Error, Result};

// ───────────────────────────── Ejecutor ─────────────────────────────

/// Qué pasa tras entregar una fila.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paso {
    /// Seguir leyendo.
    Seguir,
    /// El cupo se cerró: no se quieren más filas de este conjunto.
    Parar,
    /// Cancelado o la interfaz ya no escucha.
    Cancelado,
}

/// Cómo terminó una sentencia.
#[derive(Debug)]
pub enum Fin {
    Bien,
    /// Error de la sentencia (la sesión sigue viva).
    Fallo(ErrorServidor),
    Cancelada,
    TiempoAgotado(Duration),
}

/// Emisor de eventos de una ejecución.
pub struct Ejecutor<'a> {
    pub peticion: &'a Peticion,
    salida: &'a Salida,
    pub control: &'a Control,
    inicio: Instant,
    siguiente_conjunto: usize,
    // Sentencia en curso.
    indice: usize,
    clase: ClaseSentencia,
    inicio_sentencia: Instant,
    primera_fila: Option<Duration>,
    devueltas: u64,
    afectadas: Option<u64>,
    // Conjunto en curso.
    conjunto: Option<usize>,
    filas_conjunto: u64,
    completo: bool,
    lote: Vec<Fila>,
    permitidas: u64,
    cupo_cerrado: bool,
    resumenes: Vec<ResumenSentencia>,
    cancelada: bool,
    /// Conjuntos devueltos por la sentencia en curso.
    resumen_conjuntos: usize,
}

impl<'a> Ejecutor<'a> {
    pub fn new(peticion: &'a Peticion, salida: &'a Salida, control: &'a Control) -> Self {
        let ahora = Instant::now();
        Ejecutor {
            peticion,
            salida,
            control,
            inicio: ahora,
            siguiente_conjunto: 0,
            indice: 0,
            clase: ClaseSentencia::Otra,
            inicio_sentencia: ahora,
            primera_fila: None,
            devueltas: 0,
            afectadas: None,
            conjunto: None,
            filas_conjunto: 0,
            completo: true,
            lote: Vec::new(),
            permitidas: 0,
            cupo_cerrado: false,
            resumenes: Vec::new(),
            cancelada: false,
            resumen_conjuntos: 0,
        }
    }

    /// Sentencias de la petición (divididas o el texto entero).
    pub fn sentencias(&self, dialecto: Dialecto) -> Vec<Sentencia> {
        if self.peticion.dividir {
            crate::sentencias::dividir(dialecto, &self.peticion.sql)
        } else {
            let t = self.peticion.sql.trim();
            if t.is_empty() {
                return Vec::new();
            }
            let ini = self.peticion.sql.len() - self.peticion.sql.trim_start().len();
            vec![Sentencia { texto: t.to_string(), rango: ini..ini + t.len(), posicion: Posicion { linea: 1, columna: 1 } }]
        }
    }

    pub fn tamano_lote(&self) -> usize {
        self.peticion.tamano_lote.max(1)
    }

    pub fn max_bytes(&self) -> usize {
        self.peticion.max_bytes_celda
    }

    pub fn cancelada(&self) -> bool {
        self.cancelada || self.control.cancelacion.cancelada()
    }

    pub fn marcar_cancelada(&mut self) {
        self.cancelada = true;
    }

    /// Envía un evento; si la interfaz ya no escucha, cuenta como cancelar.
    async fn enviar(&mut self, e: EventoEjecucion) -> bool {
        if self.salida.send(e).await.is_err() {
            self.cancelada = true;
            return false;
        }
        true
    }

    /// Empieza la sentencia `indice`.
    pub async fn empezar(&mut self, indice: usize, s: &Sentencia, clase: ClaseSentencia) {
        self.indice = indice;
        self.clase = clase;
        self.inicio_sentencia = Instant::now();
        self.primera_fila = None;
        self.devueltas = 0;
        self.afectadas = None;
        self.enviar(EventoEjecucion::Sentencia { indice, sql: s.texto.clone(), rango: s.rango.clone(), posicion: s.posicion })
            .await;
    }

    pub fn clase(&self) -> ClaseSentencia {
        self.clase
    }

    /// ¿Ha devuelto algún conjunto la sentencia en curso?
    pub fn devolvio_conjuntos(&self) -> bool {
        self.resumen_conjuntos > 0 || self.conjunto.is_some()
    }

    /// Nuevo conjunto de resultados (cierra el anterior si lo hay).
    pub async fn columnas(&mut self, columnas: Vec<Columna>) {
        if self.conjunto.is_some() {
            self.fin_conjunto().await;
        }
        let n = self.siguiente_conjunto;
        self.siguiente_conjunto += 1;
        self.conjunto = Some(n);
        self.filas_conjunto = 0;
        self.completo = true;
        self.resumen_conjuntos += 1;
        self.enviar(EventoEjecucion::Columnas { conjunto: n, sentencia: self.indice, columnas: columnas.into() }).await;
    }

    /// Entrega una fila del conjunto abierto respetando el cupo.
    pub async fn fila(&mut self, fila: Fila) -> Paso {
        if self.cancelada() {
            return Paso::Cancelado;
        }
        if self.cupo_cerrado {
            self.completo = false;
            return Paso::Parar;
        }
        if self.permitidas == 0 {
            if self.control.cupo.agotado() {
                // Lo leído hasta aquí se entrega antes de esperar.
                self.vaciar_lote().await;
                let conjunto = self.conjunto.unwrap_or(0);
                self.enviar(EventoEjecucion::EsperandoCupo { conjunto }).await;
            }
            let pedir = self.tamano_lote() as u64;
            let n = tokio::select! {
                n = self.control.cupo.tomar(pedir) => n,
                _ = self.control.cancelacion.esperar() => {
                    self.cancelada = true;
                    return Paso::Cancelado;
                }
            };
            if n == 0 {
                self.cupo_cerrado = true;
                self.completo = false;
                return Paso::Parar;
            }
            self.permitidas = n;
        }
        self.permitidas -= 1;
        if self.primera_fila.is_none() {
            self.primera_fila = Some(self.inicio_sentencia.elapsed());
        }
        self.lote.push(fila);
        self.filas_conjunto += 1;
        self.devueltas += 1;
        if self.lote.len() >= self.tamano_lote() {
            self.vaciar_lote().await;
        }
        if self.cancelada { Paso::Cancelado } else { Paso::Seguir }
    }

    async fn vaciar_lote(&mut self) {
        if self.lote.is_empty() {
            return;
        }
        let filas = std::mem::take(&mut self.lote);
        let conjunto = self.conjunto.unwrap_or(0);
        let e = EventoEjecucion::Filas { conjunto, filas };
        // Si la interfaz va detrás, el canal acotado frena aquí; la
        // cancelación debe poder interrumpir la espera.
        tokio::select! {
            r = self.salida.send(e) => {
                if r.is_err() {
                    self.cancelada = true;
                }
            }
            _ = self.control.cancelacion.esperar() => self.cancelada = true,
        }
        self.lote.reserve(self.tamano_lote().min(4096));
    }

    /// Marca el conjunto en curso como incompleto (cancelación, cupo).
    pub fn incompleto(&mut self) {
        self.completo = false;
    }

    /// Cierra el conjunto abierto.
    pub async fn fin_conjunto(&mut self) {
        if self.conjunto.is_some() {
            // Primero el lote pendiente (con el número de su conjunto).
            self.vaciar_lote().await;
            let conjunto = self.conjunto.take().unwrap_or(0);
            let filas = self.filas_conjunto;
            let completo = self.completo && !self.cancelada();
            self.enviar(EventoEjecucion::FinConjunto { conjunto, filas, completo }).await;
        }
    }

    pub fn sumar_afectadas(&mut self, n: u64) {
        self.afectadas = Some(self.afectadas.unwrap_or(0) + n);
    }

    pub async fn mensaje(&mut self, nivel: NivelMensaje, texto: String) {
        let sentencia = self.indice;
        self.enviar(EventoEjecucion::Mensaje { sentencia, nivel, texto }).await;
    }

    /// Termina la sentencia en curso.
    pub async fn terminar(&mut self, error: Option<ErrorServidor>) {
        self.fin_conjunto().await;
        let duracion = self.inicio_sentencia.elapsed();
        let afectadas = match self.clase {
            ClaseSentencia::Lectura if self.resumen_conjuntos > 0 || self.afectadas == Some(0) => None,
            _ => self.afectadas,
        };
        let r = ResumenSentencia {
            indice: self.indice,
            clase: self.clase,
            afectadas,
            devueltas: self.devueltas,
            hasta_primera_fila: self.primera_fila.unwrap_or(duracion),
            duracion,
            error,
        };
        self.resumen_conjuntos = 0;
        self.enviar(EventoEjecucion::FinSentencia(r.clone())).await;
        self.resumenes.push(r);
    }

    /// Resumen final.
    pub fn resumen(self, transaccion_abierta: bool) -> ResumenEjecucion {
        let cancelada = self.cancelada();
        ResumenEjecucion { sentencias: self.resumenes, duracion: self.inicio.elapsed(), cancelada, transaccion_abierta, base: None }
    }
}

// ───────────────────────────── Scripts ─────────────────────────────

/// Lo que cada motor aporta al bucle común.
#[async_trait]
pub trait Basica: Send {
    fn dialecto_basico(&self) -> Dialecto;
    /// `autocommit` del perfil.
    fn autocommit(&self) -> bool;
    fn transaccion(&self) -> bool;
    fn poner_transaccion(&mut self, abierta: bool);

    /// Ejecuta una sentencia enviando sus conjuntos al ejecutor.
    async fn sentencia(&mut self, sql: &str, parametros: &[Valor], ej: &mut Ejecutor<'_>) -> Result<Fin>;

    /// Ejecuta SQL sin resultados (BEGIN, SET…). Devuelve las afectadas.
    async fn simple(&mut self, sql: &str) -> Result<u64>;

    /// Ejecuta una sentencia preparada; devuelve las filas afectadas y,
    /// si `devolver`, las filas que devuelve (RETURNING/OUTPUT).
    async fn preparada(&mut self, sql: &str, parametros: &[Valor], devolver: bool) -> Result<(u64, Vec<Vec<ColumnaValor>>)>;

    /// Consulta de introspección: filas de textos (NULL = `None`).
    async fn textos(&mut self, sql: &str) -> Result<Vec<FilaTexto>>;

    /// Tipos de las columnas de una tabla para editarla (ver
    /// [`crate::edicion::TiposColumnas`]); `None` si el motor no los usa.
    async fn tipos_edicion(&mut self, _tabla: &dbcontroler_sql::RefTabla) -> Result<Option<crate::edicion::TiposColumnas>> {
        Ok(None)
    }

    /// Lee del servidor si hay una transacción abierta (tras BEGIN o
    /// COMMIT escritos por el usuario).
    async fn consultar_transaccion(&mut self) -> Result<bool>;

    /// SQL para empezar una transacción.
    fn sql_empezar(&self, aislamiento: Option<Aislamiento>) -> Vec<String> {
        let mut v = Vec::new();
        let nivel = aislamiento.map(nivel_aislamiento);
        match self.dialecto_basico() {
            Dialecto::Sqlite => v.push("BEGIN".into()),
            Dialecto::SqlServer => {
                if let Some(n) = nivel {
                    v.push(format!("SET TRANSACTION ISOLATION LEVEL {n}"));
                }
                v.push("BEGIN TRANSACTION".into());
            }
            Dialecto::MySql | Dialecto::MariaDb => {
                if let Some(n) = nivel {
                    v.push(format!("SET TRANSACTION ISOLATION LEVEL {n}"));
                }
                v.push("START TRANSACTION".into());
            }
            Dialecto::Postgres => match nivel {
                Some(n) => v.push(format!("BEGIN ISOLATION LEVEL {n}")),
                None => v.push("BEGIN".into()),
            },
        }
        v
    }
}

/// Nombre SQL de un nivel de aislamiento.
pub fn nivel_aislamiento(a: Aislamiento) -> &'static str {
    match a {
        Aislamiento::LecturaNoConfirmada => "READ UNCOMMITTED",
        Aislamiento::LecturaConfirmada => "READ COMMITTED",
        Aislamiento::LecturaRepetible => "REPEATABLE READ",
        Aislamiento::Serializable => "SERIALIZABLE",
        Aislamiento::Instantanea => "SNAPSHOT",
    }
}

/// Empieza una transacción explícita.
pub async fn empezar<S: Basica + ?Sized>(s: &mut S, aislamiento: Option<Aislamiento>) -> Result<()> {
    if s.transaccion() {
        return Err(Error::Interno("ya hay una transacción abierta".into()));
    }
    if aislamiento == Some(Aislamiento::Instantanea) && s.dialecto_basico() != Dialecto::SqlServer {
        return Err(Error::NoSoportado {
            motor: s.dialecto_basico().nombre().into(),
            operacion: "aislamiento de instantánea (SNAPSHOT)".into(),
        });
    }
    for sql in s.sql_empezar(aislamiento) {
        s.simple(&sql).await?;
    }
    s.poner_transaccion(true);
    Ok(())
}

/// Confirma la transacción abierta.
pub async fn confirmar<S: Basica + ?Sized>(s: &mut S) -> Result<()> {
    let sql = if s.dialecto_basico() == Dialecto::SqlServer { "IF @@TRANCOUNT > 0 COMMIT TRANSACTION" } else { "COMMIT" };
    s.simple(sql).await?;
    s.poner_transaccion(false);
    Ok(())
}

/// Deshace la transacción abierta.
pub async fn deshacer<S: Basica + ?Sized>(s: &mut S) -> Result<()> {
    let sql = if s.dialecto_basico() == Dialecto::SqlServer { "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION" } else { "ROLLBACK" };
    s.simple(sql).await?;
    s.poner_transaccion(false);
    Ok(())
}

/// Bucle común de [`crate::controlador::Sesion::ejecutar`].
pub async fn ejecutar_script<S: Basica + ?Sized>(
    s: &mut S,
    peticion: &Peticion,
    salida: &Salida,
    control: &Control,
) -> Result<ResumenEjecucion> {
    let dialecto = s.dialecto_basico();
    let mut ej = Ejecutor::new(peticion, salida, control);
    let lista = ej.sentencias(dialecto);
    let parametros: &[Valor] = if lista.len() == 1 { &peticion.parametros } else { &[] };
    let mut abierta_aqui = false;
    for (i, st) in lista.iter().enumerate() {
        if ej.cancelada() {
            break;
        }
        let clase = crate::sentencias::clasificar(dialecto, &st.texto);
        ej.empezar(i, st, clase).await;
        if !s.autocommit()
            && !s.transaccion()
            && matches!(clase, ClaseSentencia::Modificacion | ClaseSentencia::Definicion)
        {
            for sql in s.sql_empezar(None) {
                s.simple(&sql).await?;
            }
            s.poner_transaccion(true);
            abierta_aqui = true;
        }
        let fin = s.sentencia(&st.texto, parametros, &mut ej).await?;
        if clase == ClaseSentencia::Transaccion
            || (matches!(dialecto, Dialecto::MySql | Dialecto::MariaDb) && clase == ClaseSentencia::Definicion)
        {
            // BEGIN/COMMIT escritos a mano o DDL con confirmación implícita.
            let t = match s.consultar_transaccion().await {
                Ok(t) => t,
                Err(_) => estado_por_palabras(&st.texto, clase, s.transaccion()),
            };
            s.poner_transaccion(t);
        }
        let (error, parar) = match fin {
            Fin::Bien => (None, false),
            Fin::Fallo(e) => (Some(e), peticion.al_fallar == AlFallar::Detener),
            Fin::Cancelada => {
                ej.marcar_cancelada();
                (Some(ErrorServidor { mensaje: crate::ejecucion::MENSAJE_CANCELADA.into(), ..Default::default() }), true)
            }
            Fin::TiempoAgotado(d) => (
                Some(ErrorServidor {
                    mensaje: format!("se agotó el tiempo de espera ({} s)", d.as_secs()),
                    ..Default::default()
                }),
                peticion.al_fallar == AlFallar::Detener,
            ),
        };
        let fallo = error.is_some();
        ej.terminar(error).await;
        if fallo && s.transaccion() && dialecto == Dialecto::Postgres {
            // En PostgreSQL un error deja la transacción abortada: se
            // comprueba el estado real.
            if let Ok(t) = s.consultar_transaccion().await {
                s.poner_transaccion(t);
            }
        }
        if parar {
            if fallo && abierta_aqui && s.transaccion() && !ej.cancelada() {
                let _ = deshacer(s).await;
            }
            break;
        }
    }
    let abierta = s.transaccion();
    Ok(ej.resumen(abierta))
}

/// Estado de la transacción deducido de la sentencia cuando el servidor no
/// lo dice (MySQL sin permiso para mirar InnoDB).
pub fn estado_por_palabras(sql: &str, clase: ClaseSentencia, actual: bool) -> bool {
    let p = crate::sentencias::palabras(sql, 3);
    match p.first().map(String::as_str) {
        Some("BEGIN" | "START") => true,
        Some("COMMIT" | "END") => false,
        Some("ROLLBACK") if p.get(1).is_some_and(|x| x == "TO") => actual,
        Some("ROLLBACK") => false,
        _ if clase == ClaseSentencia::Definicion => false,
        _ => actual,
    }
}

/// Aplica un lote de cambios (ver [`crate::edicion`]).
pub async fn aplicar_lote<S: Basica + ?Sized>(s: &mut S, lote: &LoteCambios) -> Result<ResultadoCambios> {
    let dialecto = s.dialecto_basico();
    let tipos = s.tipos_edicion(&lote.tabla).await.ok().flatten();
    let preparadas = crate::edicion::preparar_con_tipos(dialecto, lote, tipos.as_ref())?;
    let mut r = ResultadoCambios { insertadas: 0, actualizadas: 0, borradas: 0, filas: Vec::new() };
    let devolver = lote.devolver_filas && dialecto != Dialecto::MySql;
    let ya_abierta = s.transaccion();
    let punto = "dbcontroler_cambios";
    if ya_abierta {
        let sql = if dialecto == Dialecto::SqlServer { format!("SAVE TRANSACTION {punto}") } else { format!("SAVEPOINT {punto}") };
        s.simple(&sql).await?;
    } else {
        for sql in s.sql_empezar(None) {
            s.simple(&sql).await?;
        }
    }
    // Las sentencias de actualizar se saltan si no cambian nada: se emparejan
    // los cambios con las preparadas por orden.
    let cambios: Vec<&CambioFila> = lote
        .cambios
        .iter()
        .filter(|c| !matches!(c, CambioFila::Actualizar { cambios, .. } if cambios.is_empty()))
        .collect();
    let resultado: Result<()> = async {
        for (p, cambio) in preparadas.iter().zip(cambios) {
            // MariaDB admite RETURNING en INSERT y DELETE, pero no en UPDATE.
            let devolver_este = devolver && !(dialecto == Dialecto::MariaDb && matches!(cambio, CambioFila::Actualizar { .. }));
            let sql = if devolver_este { con_devolucion(dialecto, &p.sql, cambio) } else { p.sql.clone() };
            let (afectadas, filas) = match s.preparada(&sql, &p.parametros, devolver_este).await {
                // SQL Server no admite OUTPUT sin INTO en tablas con
                // disparadores (error 334): se guarda sin devolver la fila.
                Err(Error::Servidor(e)) if devolver_este && dialecto == Dialecto::SqlServer && e.codigo == Some(334) => {
                    s.preparada(&p.sql, &p.parametros, false).await?
                }
                r => r?,
            };
            if let Some(esperadas) = p.esperadas
                && afectadas != esperadas
            {
                return Err(Error::FilaCambiada { esperadas, afectadas });
            }
            match cambio {
                CambioFila::Insertar { .. } => r.insertadas += afectadas,
                CambioFila::Actualizar { .. } => r.actualizadas += afectadas,
                CambioFila::Borrar { .. } => r.borradas += afectadas,
            }
            if devolver && !matches!(cambio, CambioFila::Borrar { .. }) {
                r.filas.push(filas.into_iter().next().unwrap_or_default());
            }
        }
        Ok(())
    }
    .await;
    match resultado {
        Ok(()) => {
            if ya_abierta {
                if dialecto != Dialecto::SqlServer {
                    s.simple(&format!("RELEASE SAVEPOINT {punto}")).await?;
                }
            } else {
                s.simple("COMMIT").await?;
            }
            Ok(r)
        }
        Err(e) => {
            let deshacer = if ya_abierta {
                if dialecto == Dialecto::SqlServer {
                    format!("ROLLBACK TRANSACTION {punto}")
                } else {
                    format!("ROLLBACK TO SAVEPOINT {punto}")
                }
            } else {
                "ROLLBACK".to_string()
            };
            let _ = s.simple(&deshacer).await;
            Err(e)
        }
    }
}

/// Añade `RETURNING *` u `OUTPUT inserted.*` a una sentencia de edición.
fn con_devolucion(dialecto: Dialecto, sql: &str, cambio: &CambioFila) -> String {
    match dialecto {
        Dialecto::SqlServer => {
            let salida = match cambio {
                CambioFila::Borrar { .. } => "OUTPUT deleted.*",
                _ => "OUTPUT inserted.*",
            };
            // INSERT INTO t (…) OUTPUT … VALUES (…) / UPDATE t SET … OUTPUT … WHERE …
            // DELETE FROM t OUTPUT … WHERE …
            if let Some(i) = sql.find(" VALUES (").or_else(|| sql.find(" DEFAULT VALUES")) {
                format!("{} {salida}{}", &sql[..i], &sql[i..])
            } else if let Some(i) = sql.rfind(" WHERE ") {
                format!("{} {salida}{}", &sql[..i], &sql[i..])
            } else {
                sql.to_string()
            }
        }
        _ => format!("{sql} RETURNING *"),
    }
}

// ───────────────────────────── Filas de texto ─────────────────────────────

/// Fila de una consulta de introspección, como textos.
#[derive(Debug, Clone, Default)]
pub struct FilaTexto(pub Vec<Option<String>>);

impl FilaTexto {
    /// Texto (vacío si es NULL).
    pub fn s(&self, i: usize) -> String {
        self.o(i).unwrap_or_default()
    }
    /// Texto o `None` si es NULL o está vacío.
    pub fn o(&self, i: usize) -> Option<String> {
        self.0.get(i).cloned().flatten()
    }
    /// Texto no vacío.
    pub fn nv(&self, i: usize) -> Option<String> {
        self.o(i).filter(|s| !s.is_empty())
    }
    pub fn n(&self, i: usize) -> Option<i64> {
        self.0.get(i)?.as_deref().and_then(|t| {
            let t = t.trim();
            t.parse::<i64>().ok().or_else(|| t.parse::<f64>().ok().map(|f| f as i64))
        })
    }
    pub fn u(&self, i: usize) -> Option<u64> {
        self.n(i).and_then(|n| u64::try_from(n).ok())
    }
    /// Verdadero para `t`, `true`, `1`, `YES`, `sí`.
    pub fn b(&self, i: usize) -> bool {
        matches!(self.0.get(i).cloned().flatten().as_deref().map(str::to_ascii_lowercase).as_deref(), Some("t" | "true" | "1" | "yes" | "y" | "on"))
    }
    /// Fecha y hora (para «creado» y «modificado»).
    pub fn fecha(&self, i: usize) -> Option<chrono::NaiveDateTime> {
        let t = self.o(i)?;
        let t = t.trim();
        crate::valor::leer_fecha_hora(t).or_else(|| {
            crate::valor::leer_fecha_hora_zona(t).map(|d| d.naive_local()).or_else(|| {
                // «2026-11-30 10:20:30.123+01» (PostgreSQL).
                let sin_zona = t.rsplit_once(['+', '-']).map(|(a, _)| a).filter(|a| a.len() >= 19)?;
                crate::valor::leer_fecha_hora(sin_zona)
            })
        })
    }
}

// ───────────────────────────── Recortes ─────────────────────────────

/// Bytes del principio que se guardan de un valor recortado.
const INICIO_RECORTE: usize = 4096;

/// Texto, recortado si pasa de `max` bytes (0 = sin límite).
pub fn texto(s: String, max: usize) -> Valor {
    if max == 0 || s.len() <= max {
        return Valor::Texto(s);
    }
    let mut corte = max.min(INICIO_RECORTE);
    while !s.is_char_boundary(corte) {
        corte -= 1;
    }
    Valor::Recortado(Box::new(Recorte { inicio: s[..corte].to_string(), bytes: s.len() as u64, binario: false }))
}

/// Binario, recortado si pasa de `max` bytes (0 = sin límite).
pub fn binario(b: Vec<u8>, max: usize) -> Valor {
    if max == 0 || b.len() <= max {
        return Valor::Binario(b);
    }
    let mut inicio = String::from("0x");
    for x in b.iter().take(64) {
        inicio.push_str(&format!("{x:02X}"));
    }
    Valor::Recortado(Box::new(Recorte { inicio, bytes: b.len() as u64, binario: true }))
}

/// Valor de un tipo sin equivalente.
pub fn otro(tipo: &str, texto: String) -> Valor {
    Valor::Otro(Box::new(crate::valor::ValorOtro { tipo: tipo.to_string(), texto }))
}

// ───────────────────────────── sqlx ─────────────────────────────

/// Error de una sentencia de sqlx: `Ok(error del servidor)` si la sesión
/// sigue viva, `Err` si la conexión se ha perdido.
pub fn error_de_sentencia(e: sqlx::Error) -> Result<ErrorServidor> {
    match e {
        sqlx::Error::Database(db) => Ok(error_servidor(db.as_ref())),
        sqlx::Error::ColumnDecode { index, source } => {
            Ok(ErrorServidor { mensaje: format!("no se pudo leer la columna {index}: {source}"), ..Default::default() })
        }
        sqlx::Error::Decode(source) => Ok(ErrorServidor { mensaje: format!("no se pudo leer un valor: {source}"), ..Default::default() }),
        sqlx::Error::Encode(source) => {
            Ok(ErrorServidor { mensaje: format!("no se pudo enviar un parámetro: {source}"), ..Default::default() })
        }
        sqlx::Error::TypeNotFound { type_name } => {
            Ok(ErrorServidor { mensaje: format!("tipo desconocido: {type_name}"), ..Default::default() })
        }
        otro => Err(error_sqlx(otro)),
    }
}

/// Datos de un error del servidor según el motor.
pub fn error_servidor(db: &dyn sqlx::error::DatabaseError) -> ErrorServidor {
    let mut e = ErrorServidor { mensaje: db.message().to_string(), ..Default::default() };
    if let Some(pg) = db.try_downcast_ref::<sqlx::postgres::PgDatabaseError>() {
        e.sqlstate = Some(pg.code().to_string());
        e.detalle = pg.detail().map(str::to_string);
        e.pista = pg.hint().map(str::to_string);
        if let Some(sqlx::postgres::PgErrorPosition::Original(p)) = pg.position() {
            e.posicion = Some(p as u32);
        }
    } else if let Some(my) = db.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>() {
        e.codigo = Some(i64::from(my.number()));
        e.sqlstate = my.code().map(str::to_string);
    } else if let Some(code) = db.code() {
        // SQLite: código extendido.
        e.codigo = code.parse().ok();
    }
    e
}

/// Error de sqlx a error del motor (conexión, autenticación, TLS…).
pub fn error_sqlx(e: sqlx::Error) -> Error {
    match e {
        sqlx::Error::Database(db) => {
            let s = error_servidor(db.as_ref());
            let codigo = s.sqlstate.as_deref().unwrap_or("");
            // Una base que no existe es un error del servidor (se traduce
            // como tal): se llegó a él y respondió.
            if codigo.starts_with("28") || s.codigo == Some(1045) || s.codigo == Some(1698) {
                Error::Autenticacion(s.mensaje)
            } else {
                Error::Servidor(s)
            }
        }
        // rustls entrega los fallos del acuerdo TLS como E/S.
        sqlx::Error::Io(e) if crate::tls::negociacion_en_io(&e) => Error::NegociacionTls { detalle: e.to_string(), inicio_siempre_cifrado: false },
        sqlx::Error::Io(e) => crate::tls::error_io(e),
        sqlx::Error::Tls(e) => {
            let negociacion = match e.downcast_ref::<rustls::Error>() {
                Some(r) => crate::tls::es_negociacion(r),
                None => crate::tls::texto_es_negociacion(&e.to_string()),
            };
            if negociacion {
                Error::NegociacionTls { detalle: e.to_string(), inicio_siempre_cifrado: false }
            } else {
                Error::Tls(e.to_string())
            }
        }
        sqlx::Error::Configuration(e) => Error::Configuracion(e.to_string()),
        sqlx::Error::Protocol(e) => Error::Conexion(format!("protocolo: {e}")),
        sqlx::Error::PoolTimedOut => Error::TiempoAgotado(0),
        sqlx::Error::WorkerCrashed => Error::Conexion("el hilo de SQLite se detuvo".into()),
        otro => Error::Interno(otro.to_string()),
    }
}

/// Lee un flujo de sqlx (varios conjuntos) y lo entrega al ejecutor.
///
/// * `afectadas`: filas afectadas de un resultado de sentencia.
/// * `columnas`: columnas a partir de la primera fila de un conjunto.
/// * `convertir`: fila de sqlx a [`Fila`].
pub async fn consumir_sqlx<'f, R, Q>(
    ej: &mut Ejecutor<'_>,
    mut flujo: BoxStream<'f, std::result::Result<sqlx::Either<Q, R>, sqlx::Error>>,
    afectadas: impl Fn(&Q) -> u64,
    columnas: impl Fn(&R) -> Vec<Columna>,
    convertir: impl Fn(&R, &[Columna], usize) -> Fila,
    cancelador: Option<Arc<dyn CanceladorServidor>>,
) -> Result<Fin> {
    let limite = ej.peticion.tiempo_limite;
    let plazo = limite.map(|d| tokio::time::Instant::now() + d);
    let mut cols: Option<Vec<Columna>> = None;
    let mut descartando = false;
    let max = ej.max_bytes();
    let control = ej.control.clone();
    loop {
        let siguiente = tokio::select! {
            biased;
            _ = control.cancelacion.esperar() => {
                if let Some(c) = &cancelador {
                    let _ = c.cancelar().await;
                }
                ej.incompleto();
                return Ok(Fin::Cancelada);
            }
            _ = async {
                match plazo {
                    Some(p) => tokio::time::sleep_until(p).await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(c) = &cancelador {
                    let _ = c.cancelar().await;
                }
                ej.incompleto();
                return Ok(Fin::TiempoAgotado(limite.unwrap_or_default()));
            }
            s = flujo.next() => s,
        };
        match siguiente {
            None => break,
            Some(Ok(sqlx::Either::Left(q))) => {
                if cols.is_some() {
                    ej.fin_conjunto().await;
                    cols = None;
                    descartando = false;
                } else {
                    ej.sumar_afectadas(afectadas(&q));
                }
            }
            Some(Ok(sqlx::Either::Right(fila))) => {
                if cols.is_none() {
                    let c = columnas(&fila);
                    ej.columnas(c.clone()).await;
                    cols = Some(c);
                }
                if descartando {
                    continue;
                }
                let c = cols.as_deref().unwrap_or(&[]);
                match ej.fila(convertir(&fila, c, max)).await {
                    Paso::Seguir => {}
                    Paso::Parar => descartando = true,
                    Paso::Cancelado => {
                        if let Some(c) = &cancelador {
                            let _ = c.cancelar().await;
                        }
                        ej.incompleto();
                        return Ok(Fin::Cancelada);
                    }
                }
            }
            Some(Err(e)) => {
                if cols.is_some() {
                    ej.incompleto();
                }
                return Ok(Fin::Fallo(error_de_sentencia(e)?));
            }
        }
    }
    if cols.is_some() {
        ej.fin_conjunto().await;
    }
    Ok(Fin::Bien)
}

/// Espera `futuro` con el tiempo de conexión del perfil.
pub async fn con_espera<T>(segundos: u32, futuro: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    let s = u64::from(segundos.max(1));
    match tokio::time::timeout(Duration::from_secs(s), futuro).await {
        Ok(r) => r,
        Err(_) => Err(Error::Inalcanzable(format!("el servidor no ha respondido en {s} s"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ejecucion::Cupo;

    #[test]
    fn recortes() {
        assert_eq!(texto("hola".into(), 0), Valor::Texto("hola".into()));
        let Valor::Recortado(r) = texto("ñandú".repeat(10), 7) else { panic!() };
        assert_eq!(r.inicio, "ñandú");
        assert!(!r.binario);
        let Valor::Recortado(r) = binario(vec![1; 100], 10) else { panic!() };
        assert_eq!(r.bytes, 100);
        assert!(r.binario);
    }

    #[test]
    fn devolucion_en_sql_server() {
        let i = CambioFila::Insertar { valores: vec![] };
        assert_eq!(
            con_devolucion(Dialecto::SqlServer, "INSERT INTO t ([a]) VALUES (@P1)", &i),
            "INSERT INTO t ([a]) OUTPUT inserted.* VALUES (@P1)"
        );
        let b = CambioFila::Borrar { clave: vec![] };
        assert_eq!(con_devolucion(Dialecto::SqlServer, "DELETE FROM t WHERE [id] = @P1", &b), "DELETE FROM t OUTPUT deleted.* WHERE [id] = @P1");
        assert_eq!(con_devolucion(Dialecto::Postgres, "DELETE FROM t WHERE x = $1", &b), "DELETE FROM t WHERE x = $1 RETURNING *");
    }

    #[test]
    fn el_ejecutor_respeta_lotes_y_cupo() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut p = Peticion::new("SELECT 1");
            p.tamano_lote = 2;
            let (tx, rx) = async_channel::bounded(100);
            let control = Control::new(Cupo::con(3));
            let mut ej = Ejecutor::new(&p, &tx, &control);
            let s = &ej.sentencias(Dialecto::Sqlite)[0].clone();
            ej.empezar(0, s, ClaseSentencia::Lectura).await;
            ej.columnas(vec![Columna::simple("x", "int", crate::TipoLogico::Entero)]).await;
            for i in 0..3 {
                assert_eq!(ej.fila(vec![Valor::Entero(i)].into()).await, Paso::Seguir);
            }
            let cupo = control.cupo.clone();
            let (paso, ()) = tokio::join!(ej.fila(vec![Valor::Entero(3)].into()), async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                cupo.ampliar(Some(1));
            });
            assert_eq!(paso, Paso::Seguir);
            control.cupo.cerrar();
            assert_eq!(ej.fila(vec![Valor::Entero(9)].into()).await, Paso::Parar);
            ej.terminar(None).await;
            let r = ej.resumen(false);
            assert_eq!(r.sentencias[0].devueltas, 4);
            drop(tx);
            let mut lotes = Vec::new();
            while let Ok(e) = rx.recv().await {
                lotes.push(e);
            }
            assert!(matches!(lotes[0], EventoEjecucion::Sentencia { .. }));
            assert!(matches!(lotes[1], EventoEjecucion::Columnas { conjunto: 0, .. }));
            assert!(matches!(&lotes[2], EventoEjecucion::Filas { filas, .. } if filas.len() == 2));
            assert!(matches!(&lotes[3], EventoEjecucion::Filas { filas, .. } if filas.len() == 1));
            assert!(matches!(&lotes[4], EventoEjecucion::EsperandoCupo { .. }));
            assert!(matches!(&lotes[5], EventoEjecucion::Filas { filas, .. } if filas.len() == 1));
            assert!(matches!(&lotes[6], EventoEjecucion::FinConjunto { filas: 4, completo: false, .. }));
            assert!(matches!(&lotes[7], EventoEjecucion::FinSentencia(_)));
        });
    }
}
