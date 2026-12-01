//! Asistente guiado: «quiero ver / contar / sumar … de … donde …».
//!
//! Dos formas de usarlo, las dos deterministas (sin servicios externos):
//!
//! 1. Formulario paso a paso en la interfaz: se rellena un
//!    [`PeticionGuiada`] con desplegables (acción, tabla, campo, filtros,
//!    agrupación, orden, límite).
//! 2. Una frase en español que se interpreta con un analizador de reglas y
//!    el catálogo ([`interpretar`]): «contar pedidos por país del cliente
//!    donde total mayor que 100 ordenado de mayor a menor, los 10
//!    primeros». La interpretación se enseña rellenando el mismo
//!    formulario, para que el usuario la corrija.
//!
//! En los dos casos el resultado es un [`ModeloConsulta`] y, con él, SQL.

use serde::{Deserialize, Serialize};

use crate::catalogo::{ColumnaCat, TablaCat};
use crate::completado::alias_para;
use crate::constructor::{
    Agregado, ColumnaSalida, Condicion, Conector, ElementoFiltro, Expresion, GrupoCondiciones, IdNodo, ModeloConsulta,
    NodoTabla, Operador, Orden, RefColumna, TipoUnion, Union, ValorFiltro, es_numero, singular,
};
use crate::errores::parecidos;
use crate::{Catalogo, Dialecto, Error, RefTabla, Result};

/// Qué se quiere obtener.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Accion {
    /// Ver filas.
    Ver,
    Contar,
    /// Contar valores distintos de un campo.
    ContarDistintos,
    Sumar,
    Media,
    Maximo,
    Minimo,
}

impl Accion {
    /// Agregado equivalente (ninguno para `Ver`).
    pub fn agregado(self) -> Option<Agregado> {
        match self {
            Accion::Ver => None,
            Accion::Contar => Some(Agregado::Contar),
            Accion::ContarDistintos => Some(Agregado::ContarDistintos),
            Accion::Sumar => Some(Agregado::Sumar),
            Accion::Media => Some(Agregado::Media),
            Accion::Maximo => Some(Agregado::Maximo),
            Accion::Minimo => Some(Agregado::Minimo),
        }
    }
}

/// Campo de una tabla, posiblemente de otra unida por clave foránea
/// («país del cliente» = `clientes.pais` siguiendo `pedidos.cliente_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CampoGuiado {
    pub tabla: RefTabla,
    pub columna: String,
}

/// Condición en lenguaje del asistente.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CondicionGuiada {
    pub campo: CampoGuiado,
    pub operador: Operador,
    /// Valores escritos por el usuario (uno, dos para «entre», varios para
    /// «es uno de»).
    pub valores: Vec<String>,
}

/// Petición del asistente.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeticionGuiada {
    pub accion: Accion,
    /// Tabla principal («de pedidos»).
    pub de: RefTabla,
    /// Campos a ver o el campo a sumar/promediar…
    pub campos: Vec<CampoGuiado>,
    pub donde: Vec<CondicionGuiada>,
    /// «por país del cliente».
    pub agrupar_por: Vec<CampoGuiado>,
    /// Orden: campo (o `None` = el resultado del agregado) y si es
    /// descendente.
    pub ordenar: Option<(Option<CampoGuiado>, bool)>,
    pub limite: Option<u64>,
}

/// Construye el modelo (añade las uniones necesarias para llegar a los
/// campos de otras tablas por el camino de claves foráneas más corto).
///
/// Los valores de las condiciones se interpretan según el tipo de la
/// columna (números, booleanos `sí`/`no`, fechas `31/01/2026`). Para las
/// columnas de fecha se entienden también fechas relativas: `hoy`, `ayer`,
/// `mañana`, `esta semana`, `la semana pasada`, `este mes`, `el mes
/// pasado`, `este año`, `el año pasado`, `últimos 7 días`, `últimas 2
/// semanas` y `últimos 3 meses`; se convierten en un rango
/// (`fecha >= inicio AND fecha < fin`) con las funciones de fecha del
/// dialecto.
pub fn a_modelo(catalogo: &Catalogo, peticion: &PeticionGuiada) -> Result<ModeloConsulta> {
    let principal = catalogo
        .tabla(peticion.de.esquema.as_deref(), &peticion.de.nombre)
        .ok_or_else(|| Error::Invalido(format!("No existe la tabla «{}»", peticion.de.nombre)))?;
    let mut c = Constructor { cat: catalogo, d: catalogo.dialecto, m: ModeloConsulta { agrupacion_automatica: true, ..Default::default() }, nodos: Vec::new() };
    c.anadir(principal.tabla.clone(), 0, None);
    let raiz = c.m.tablas[0].id;
    let agregado = peticion.accion.agregado();
    // Columnas de salida.
    let mut grupos = Vec::new();
    for g in &peticion.agrupar_por {
        let rc = c.columna(g)?;
        grupos.push(rc.clone());
        c.m.columnas.push(ColumnaSalida { expresion: Expresion::Columna(rc), agregado: None, alias: None, visible: true });
    }
    match peticion.accion {
        Accion::Ver => {
            for campo in &peticion.campos {
                let rc = c.columna(campo)?;
                let e = Expresion::Columna(rc);
                if !c.m.columnas.iter().any(|x| x.expresion == e) {
                    c.m.columnas.push(ColumnaSalida { expresion: e, agregado: None, alias: None, visible: true });
                }
            }
            if peticion.campos.is_empty() && !grupos.is_empty() {
                // «ver los países de los clientes»: valores distintos.
                c.m.distintas = true;
            }
        }
        Accion::Contar => {
            c.m.columnas.push(ColumnaSalida {
                expresion: Expresion::Todas(None),
                agregado: Some(Agregado::Contar),
                alias: Some("cantidad".into()),
                visible: true,
            });
        }
        otra => {
            let campo = peticion.campos.first().ok_or_else(|| {
                Error::Invalido(format!("Indique qué campo quiere {}", match otra {
                    Accion::ContarDistintos => "contar sin repetir",
                    Accion::Sumar => "sumar",
                    Accion::Media => "promediar",
                    Accion::Maximo => "usar para el máximo",
                    _ => "usar para el mínimo",
                }))
            })?;
            let rc = c.columna(campo)?;
            let prefijo = match otra {
                Accion::ContarDistintos => "distintos",
                Accion::Sumar => "suma",
                Accion::Media => "media",
                Accion::Maximo => "maximo",
                _ => "minimo",
            };
            let alias = format!("{prefijo}_{}", rc.columna.to_lowercase().replace(' ', "_"));
            c.m.columnas.push(ColumnaSalida { expresion: Expresion::Columna(rc), agregado, alias: Some(alias), visible: true });
        }
    }
    if peticion.accion == Accion::Ver && c.m.columnas.is_empty() && c.m.tablas.len() > 1 {
        c.m.columnas.push(ColumnaSalida { expresion: Expresion::Todas(Some(raiz)), agregado: None, alias: None, visible: true });
    }
    // Condiciones.
    for cond in &peticion.donde {
        let rc = c.columna(&cond.campo)?;
        let tipo = c.tipo_de(&cond.campo);
        for e in condiciones(c.d, rc, &tipo, cond)? {
            c.m.filtro.elementos.push(e);
        }
    }
    // Orden.
    if let Some((campo, desc)) = &peticion.ordenar {
        match campo {
            Some(campo) => {
                let rc = c.columna(campo)?;
                c.m.orden.push(Orden { expresion: Expresion::Columna(rc), agregado: None, descendente: *desc, nulos_primero: None });
            }
            None => {
                let col = c.m.columnas.iter().find(|x| x.agregado.is_some()).or_else(|| c.m.columnas.first()).cloned();
                match col {
                    Some(x) if !matches!(x.expresion, Expresion::Todas(_)) || x.agregado.is_some() => {
                        c.m.orden.push(Orden { expresion: x.expresion, agregado: x.agregado, descendente: *desc, nulos_primero: None });
                    }
                    _ => {
                        // Por la clave primaria de la tabla principal.
                        for pk in principal.clave_primaria() {
                            c.m.orden.push(Orden {
                                expresion: Expresion::Columna(RefColumna { nodo: raiz, columna: pk.to_string() }),
                                agregado: None,
                                descendente: *desc,
                                nulos_primero: None,
                            });
                        }
                    }
                }
            }
        }
    }
    c.m.limite = peticion.limite;
    Ok(c.m)
}

/// Construcción del modelo con las tablas que hacen falta.
struct Constructor<'c> {
    cat: &'c Catalogo,
    d: Dialecto,
    m: ModeloConsulta,
    /// Tabla del catálogo de cada nodo.
    nodos: Vec<(RefTabla, IdNodo)>,
}

impl<'c> Constructor<'c> {
    fn anadir(&mut self, t: RefTabla, nivel: usize, union: Option<Union>) -> IdNodo {
        let existentes: Vec<String> = self.m.tablas.iter().map(|n| n.alias.clone()).collect();
        let id = self.m.id_libre();
        let alias = alias_para(&t.nombre, &existentes);
        let en_nivel = self.m.tablas.iter().filter(|n| (n.x - 40.0) / 280.0 == nivel as f32).count();
        self.m.tablas.push(NodoTabla {
            id,
            tabla: t.clone(),
            alias,
            x: 40.0 + nivel as f32 * 280.0,
            y: 40.0 + en_nivel as f32 * 220.0,
            plegada: false,
            subconsulta: None,
        });
        self.nodos.push((t, id));
        if let Some(mut u) = union {
            u.derecha = id;
            self.m.uniones.push(u);
        }
        id
    }

    fn nodo(&self, t: &RefTabla) -> Option<IdNodo> {
        self.nodos.iter().find(|(r, _)| r == t).map(|(_, id)| *id)
    }

    /// Nodo de la tabla, añadiendo las del camino de claves foráneas desde
    /// la principal si no están.
    fn nodo_para(&mut self, destino: &TablaCat) -> Result<IdNodo> {
        if let Some(id) = self.nodo(&destino.tabla) {
            return Ok(id);
        }
        let origen = self.nodos[0].0.clone();
        let camino = camino_foraneas(self.cat, &origen, &destino.tabla).ok_or_else(|| {
            Error::Invalido(format!("No hay ninguna relación (clave foránea) entre {} y {}", origen.nombre, destino.tabla.nombre))
        })?;
        let mut nivel = 0;
        let mut actual = self.nodo(&origen).unwrap_or(1);
        for paso in camino {
            nivel += 1;
            if let Some(id) = self.nodo(&paso.hacia) {
                actual = id;
                continue;
            }
            // Hija → madre con columnas que admiten NULL: LEFT JOIN para no
            // perder las filas sin madre.
            let tipo = if paso.hija_a_madre && paso.nulable { TipoUnion::Izquierda } else { TipoUnion::Interna };
            let u = Union { tipo, izquierda: actual, derecha: 0, parejas: paso.parejas.clone(), de_foranea: true };
            actual = self.anadir(paso.hacia.clone(), nivel, Some(u));
        }
        Ok(actual)
    }

    fn tabla_cat(&self, t: &RefTabla) -> Result<&'c TablaCat> {
        let cat: &'c Catalogo = self.cat;
        cat.tabla(t.esquema.as_deref(), &t.nombre).ok_or_else(|| Error::Invalido(format!("No existe la tabla «{}»", t.nombre)))
    }

    fn columna(&mut self, campo: &CampoGuiado) -> Result<RefColumna> {
        let t = self.tabla_cat(&campo.tabla)?;
        let col = t.columna(&campo.columna).ok_or_else(|| {
            let nombres: Vec<&str> = t.columnas.iter().map(|c| c.nombre.as_str()).collect();
            let quiza = parecidos(&campo.columna, &nombres).first().map(|p| format!(" ¿«{p}»?")).unwrap_or_default();
            Error::Invalido(format!("La tabla {} no tiene la columna «{}».{quiza}", t.tabla.nombre, campo.columna))
        })?;
        let nombre = col.nombre.clone();
        let nodo = self.nodo_para(t)?;
        Ok(RefColumna { nodo, columna: nombre })
    }

    fn tipo_de(&self, campo: &CampoGuiado) -> String {
        self.cat
            .tabla(campo.tabla.esquema.as_deref(), &campo.tabla.nombre)
            .and_then(|t| t.columna(&campo.columna))
            .map(|c| c.tipo.to_lowercase())
            .unwrap_or_default()
    }
}

/// Paso de un camino de claves foráneas.
#[derive(Debug, Clone)]
struct Paso {
    hacia: RefTabla,
    /// (columna de la tabla de partida, columna de `hacia`).
    parejas: Vec<(String, String)>,
    hija_a_madre: bool,
    nulable: bool,
}

/// Camino más corto (en saltos) por claves foráneas, en cualquier sentido.
fn camino_foraneas(cat: &Catalogo, origen: &RefTabla, destino: &RefTabla) -> Option<Vec<Paso>> {
    use std::collections::{HashMap, VecDeque};
    if origen == destino {
        return Some(Vec::new());
    }
    // Aristas: por cada tabla, sus vecinos.
    let mut vecinos: HashMap<&RefTabla, Vec<(&RefTabla, Paso)>> = HashMap::new();
    for t in &cat.tablas {
        for f in &t.foraneas {
            let Some(madre) = cat.tabla(f.destino.esquema.as_deref(), &f.destino.nombre) else {
                continue;
            };
            let nulable = f.columnas.iter().any(|c| t.columna(c).is_some_and(|x| x.nulable));
            vecinos.entry(&t.tabla).or_default().push((
                &madre.tabla,
                Paso {
                    hacia: madre.tabla.clone(),
                    parejas: f.columnas.iter().cloned().zip(f.columnas_destino.iter().cloned()).collect(),
                    hija_a_madre: true,
                    nulable,
                },
            ));
            vecinos.entry(&madre.tabla).or_default().push((
                &t.tabla,
                Paso {
                    hacia: t.tabla.clone(),
                    parejas: f.columnas_destino.iter().cloned().zip(f.columnas.iter().cloned()).collect(),
                    hija_a_madre: false,
                    nulable,
                },
            ));
        }
    }
    let mut previo: HashMap<&RefTabla, (&RefTabla, Paso)> = HashMap::new();
    let mut cola = VecDeque::from([origen]);
    let mut vistos = vec![origen];
    while let Some(a) = cola.pop_front() {
        if a == destino {
            break;
        }
        for (b, paso) in vecinos.get(a).into_iter().flatten() {
            if !vistos.contains(b) {
                vistos.push(b);
                previo.insert(b, (a, paso.clone()));
                cola.push_back(b);
            }
        }
    }
    let mut camino = Vec::new();
    let mut actual = destino;
    while actual != origen {
        let (a, paso) = previo.get(actual)?;
        camino.push(paso.clone());
        actual = a;
    }
    camino.reverse();
    Some(camino)
}

fn es_tipo_numerico(t: &str) -> bool {
    let t = t.to_lowercase();
    !t.starts_with("tinyint(1)")
        && ["int", "numeric", "decimal", "float", "double", "real", "money", "number", "serial"].iter().any(|x| t.contains(x))
}

fn es_tipo_booleano(t: &str) -> bool {
    let t = t.to_lowercase();
    t == "bool" || t == "boolean" || t == "bit" || t.starts_with("tinyint(1)")
}

fn es_tipo_fecha(t: &str) -> bool {
    let t = t.to_lowercase();
    ["date", "time", "timestamp"].iter().any(|x| t.contains(x))
}

/// Punto en el tiempo relativo a hoy.
#[derive(Debug, Clone, Copy)]
enum Punto {
    Hoy(i64),
    Semana(i64),
    Mes(i64),
    Ano(i64),
    /// Hoy menos n meses.
    MesesAtras(i64),
}

/// Expresión SQL del punto en el dialecto (una fecha sin hora).
fn punto_sql(d: Dialecto, p: Punto) -> String {
    use Dialecto::*;
    let con_signo = |n: i64| if n >= 0 { format!("+{n}") } else { n.to_string() };
    match (d, p) {
        (MySql | MariaDb, Punto::Hoy(0)) => "CURDATE()".into(),
        (MySql | MariaDb, Punto::Hoy(n)) => format!("CURDATE() {} INTERVAL {} DAY", if n > 0 { "+" } else { "-" }, n.abs()),
        (MySql | MariaDb, Punto::Semana(n)) => {
            format!("CURDATE() - INTERVAL WEEKDAY(CURDATE()) DAY{}", if n == 0 { String::new() } else { format!(" + INTERVAL {} DAY", 7 * n) })
        }
        (MySql | MariaDb, Punto::Mes(n)) => format!(
            "CURDATE() - INTERVAL (DAYOFMONTH(CURDATE()) - 1) DAY{}",
            if n == 0 { String::new() } else { format!(" + INTERVAL {n} MONTH") }
        ),
        (MySql | MariaDb, Punto::Ano(n)) => {
            format!("MAKEDATE(YEAR(CURDATE()){}, 1)", if n == 0 { String::new() } else { format!(" {} {}", if n > 0 { "+" } else { "-" }, n.abs()) })
        }
        (MySql | MariaDb, Punto::MesesAtras(n)) => format!("CURDATE() - INTERVAL {n} MONTH"),
        (Postgres, Punto::Hoy(0)) => "CURRENT_DATE".into(),
        (Postgres, Punto::Hoy(n)) => format!("CURRENT_DATE {} {}", if n > 0 { "+" } else { "-" }, n.abs()),
        (Postgres, Punto::Semana(n)) => {
            let base = "CAST(date_trunc('week', CURRENT_DATE) AS date)";
            if n == 0 { base.into() } else { format!("{base} {} {}", if n > 0 { "+" } else { "-" }, (7 * n).abs()) }
        }
        (Postgres, Punto::Mes(n)) => {
            if n == 0 {
                "CAST(date_trunc('month', CURRENT_DATE) AS date)".into()
            } else {
                format!("CAST(date_trunc('month', CURRENT_DATE) + INTERVAL '{n} month' AS date)")
            }
        }
        (Postgres, Punto::Ano(n)) => {
            if n == 0 {
                "CAST(date_trunc('year', CURRENT_DATE) AS date)".into()
            } else {
                format!("CAST(date_trunc('year', CURRENT_DATE) + INTERVAL '{n} year' AS date)")
            }
        }
        (Postgres, Punto::MesesAtras(n)) => format!("CAST(CURRENT_DATE - INTERVAL '{n} month' AS date)"),
        (Sqlite, Punto::Hoy(0)) => "date('now')".into(),
        (Sqlite, Punto::Hoy(n)) => format!("date('now', '{} day')", con_signo(n)),
        (Sqlite, Punto::Semana(n)) => {
            if n == 0 {
                "date('now', 'weekday 0', '-6 day')".into()
            } else {
                format!("date('now', 'weekday 0', '-6 day', '{} day')", con_signo(7 * n))
            }
        }
        (Sqlite, Punto::Mes(n)) => {
            if n == 0 { "date('now', 'start of month')".into() } else { format!("date('now', 'start of month', '{} month')", con_signo(n)) }
        }
        (Sqlite, Punto::Ano(n)) => {
            if n == 0 { "date('now', 'start of year')".into() } else { format!("date('now', 'start of year', '{} year')", con_signo(n)) }
        }
        (Sqlite, Punto::MesesAtras(n)) => format!("date('now', '-{n} month')"),
        (SqlServer, Punto::Hoy(0)) => "CAST(GETDATE() AS date)".into(),
        (SqlServer, Punto::Hoy(n)) => format!("DATEADD(day, {n}, CAST(GETDATE() AS date))"),
        (SqlServer, Punto::Semana(n)) => {
            let base = "DATEADD(day, -((DATEPART(weekday, GETDATE()) + @@DATEFIRST - 2) % 7), CAST(GETDATE() AS date))";
            if n == 0 { base.into() } else { format!("DATEADD(day, {}, {base})", 7 * n) }
        }
        (SqlServer, Punto::Mes(n)) => {
            let base = "DATEFROMPARTS(YEAR(GETDATE()), MONTH(GETDATE()), 1)";
            if n == 0 { base.into() } else { format!("DATEADD(month, {n}, {base})") }
        }
        (SqlServer, Punto::Ano(n)) => {
            if n == 0 { "DATEFROMPARTS(YEAR(GETDATE()), 1, 1)".into() } else { format!("DATEFROMPARTS(YEAR(GETDATE()) + {n}, 1, 1)") }
        }
        (SqlServer, Punto::MesesAtras(n)) => format!("DATEADD(month, -{n}, CAST(GETDATE() AS date))"),
    }
}

/// Rango [inicio, fin) de una fecha relativa escrita en español.
fn fecha_relativa(texto: &str) -> Option<(Punto, Punto)> {
    let t = normalizar_texto(texto);
    let p: Vec<&str> = t.split_whitespace().filter(|w| !matches!(*w, "el" | "la" | "los" | "las" | "de" | "en")).collect();
    let n = |s: &str| numero_palabra(s);
    Some(match p.as_slice() {
        ["hoy"] => (Punto::Hoy(0), Punto::Hoy(1)),
        ["ayer"] => (Punto::Hoy(-1), Punto::Hoy(0)),
        ["manana"] => (Punto::Hoy(1), Punto::Hoy(2)),
        ["esta", "semana"] => (Punto::Semana(0), Punto::Semana(1)),
        ["semana", "pasada"] => (Punto::Semana(-1), Punto::Semana(0)),
        ["este", "mes"] => (Punto::Mes(0), Punto::Mes(1)),
        ["mes", "pasado"] => (Punto::Mes(-1), Punto::Mes(0)),
        ["este", "ano"] => (Punto::Ano(0), Punto::Ano(1)),
        ["ano", "pasado"] => (Punto::Ano(-1), Punto::Ano(0)),
        ["ultimos" | "ultimas", x, "dias" | "dia"] => (Punto::Hoy(-(n(x)? as i64)), Punto::Hoy(1)),
        ["ultimas" | "ultimos", x, "semanas" | "semana"] => (Punto::Hoy(-7 * n(x)? as i64), Punto::Hoy(1)),
        ["ultimos" | "ultimas", x, "meses" | "mes"] => (Punto::MesesAtras(n(x)? as i64), Punto::Hoy(1)),
        ["ultima", "semana"] => (Punto::Hoy(-7), Punto::Hoy(1)),
        ["ultimo", "mes"] => (Punto::MesesAtras(1), Punto::Hoy(1)),
        _ => return None,
    })
}

/// Fecha `31/01/2026` o `31-01-2026` → `2026-01-31`.
fn fecha_espanola(t: &str) -> Option<String> {
    let partes: Vec<&str> = t.trim().split(['/', '-']).collect();
    if let [d, m, a] = partes.as_slice()
        && a.len() == 4
        && d.len() <= 2
        && m.len() <= 2
    {
        let (d, m, a): (u32, u32, u32) = (d.parse().ok()?, m.parse().ok()?, a.parse().ok()?);
        if (1..=31).contains(&d) && (1..=12).contains(&m) {
            return Some(format!("{a:04}-{m:02}-{d:02}"));
        }
    }
    None
}

/// Condiciones del modelo para una condición guiada.
fn condiciones(d: Dialecto, rc: RefColumna, tipo: &str, c: &CondicionGuiada) -> Result<Vec<ElementoFiltro>> {
    let izq = Expresion::Columna(rc);
    let cond = |operador: Operador, valor: ValorFiltro| {
        ElementoFiltro::Condicion(Condicion { izquierda: izq.clone(), agregado: None, operador, valor, desactivada: false })
    };
    let primero = c.valores.first().map(|s| s.trim().to_string());
    // Fechas relativas.
    if let Some(v) = &primero
        && c.valores.len() == 1
        && (es_tipo_fecha(tipo) || tipo.is_empty() || tipo.contains("text") || tipo.contains("char"))
        && let Some((ini, fin)) = fecha_relativa(v)
    {
        let a = ValorFiltro::Libre(punto_sql(d, ini));
        let b = ValorFiltro::Libre(punto_sql(d, fin));
        return Ok(match c.operador {
            Operador::Igual | Operador::Entre => vec![cond(Operador::MayorIgual, a), cond(Operador::Menor, b)],
            Operador::Mayor => vec![cond(Operador::MayorIgual, b)],
            Operador::MayorIgual => vec![cond(Operador::MayorIgual, a)],
            Operador::Menor => vec![cond(Operador::Menor, a)],
            Operador::MenorIgual => vec![cond(Operador::Menor, b)],
            Operador::Distinto => vec![ElementoFiltro::Grupo(GrupoCondiciones {
                conector: Conector::O,
                negado: false,
                elementos: vec![cond(Operador::Menor, a), cond(Operador::MayorIgual, b)],
            })],
            _ => return Err(Error::Invalido(format!("«{v}» solo se puede comparar"))),
        });
    }
    let valor = |s: &str| -> ValorFiltro {
        let s = s.trim();
        if es_tipo_booleano(tipo) {
            match normalizar_texto(s).as_str() {
                "si" | "verdadero" | "true" | "1" | "activo" | "cierto" => return ValorFiltro::Booleano(true),
                "no" | "falso" | "false" | "0" | "inactivo" => return ValorFiltro::Booleano(false),
                _ => {}
            }
        }
        let decimal = s.replace(',', ".");
        if (es_tipo_numerico(tipo) || tipo.is_empty()) && es_numero(&decimal) {
            return ValorFiltro::Numero(decimal);
        }
        if es_tipo_fecha(tipo)
            && let Some(f) = fecha_espanola(s)
        {
            return ValorFiltro::Texto(f);
        }
        ValorFiltro::Texto(s.to_string())
    };
    let falta = || Error::Invalido(format!("Falta el valor de la condición sobre {}", c.campo.columna));
    Ok(vec![match c.operador {
        Operador::EsNulo | Operador::NoEsNulo => cond(c.operador, ValorFiltro::Ninguno),
        Operador::Entre => {
            let [a, b] = c.valores.as_slice() else {
                return Err(Error::Invalido("«entre» necesita dos valores".into()));
            };
            let conv = |x: &str| match valor(x) {
                ValorFiltro::Numero(n) => n,
                ValorFiltro::Texto(t) => t,
                ValorFiltro::Booleano(b) => b.to_string(),
                _ => x.to_string(),
            };
            cond(Operador::Entre, ValorFiltro::Rango(conv(a), conv(b)))
        }
        Operador::En | Operador::NoEn => {
            if c.valores.is_empty() {
                return Err(falta());
            }
            let v = c
                .valores
                .iter()
                .map(|x| match valor(x) {
                    ValorFiltro::Numero(n) => n,
                    _ => x.trim().to_string(),
                })
                .collect();
            cond(c.operador, ValorFiltro::Lista(v))
        }
        Operador::Contiene | Operador::EmpiezaPor | Operador::TerminaEn | Operador::Como => {
            cond(c.operador, ValorFiltro::Texto(primero.ok_or_else(falta)?))
        }
        op => cond(op, valor(&primero.ok_or_else(falta)?)),
    }])
}

/// Resultado de interpretar una frase.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Interpretacion {
    pub peticion: PeticionGuiada,
    /// Cómo se ha entendido, en español, para confirmarlo.
    pub entendido: String,
    /// Partes de la frase que no se han usado.
    pub ignorado: Vec<String>,
    /// 0..=100: cuánto encaja la frase con el catálogo.
    pub confianza: u8,
}

/// Interpreta una frase en español. Reconoce verbos (ver, mostrar, listar,
/// contar, cuántos, sumar, total, media, promedio, máximo, mínimo…),
/// nombres de tablas y columnas (singular/plural, sin tildes, con
/// guiones bajos o espacios), comparaciones («mayor que», «entre … y …»,
/// «contiene», «empieza por», «es nulo», «hoy», «este mes»…), «por …»,
/// «ordenado por …», «de mayor a menor» y «los N primeros».
///
/// Los valores entre comillas (`'…'`, `"…"`, `«…»`) se toman tal cual.
/// Las condiciones se unen siempre con Y; una «o» entre condiciones se
/// deja en `ignorado`, salvo en «es a o b», que es una lista.
pub fn interpretar(catalogo: &Catalogo, frase: &str) -> Result<Interpretacion> {
    let p = trocear(frase);
    if p.iter().all(|x| x.norm.is_empty()) {
        return Err(Error::FraseNoEntendida("la frase está vacía".into()));
    }
    Interprete { cat: catalogo, principal: None, p, avisos: Vec::new(), puntos: 0, max_puntos: 0 }.interpretar()
}

/// Palabra de la frase.
#[derive(Debug, Clone)]
struct Palabra {
    orig: String,
    norm: String,
    /// Valor entre comillas.
    literal: bool,
    usada: bool,
}

/// Minúsculas sin tildes (ñ → n).
pub(crate) fn normalizar_texto(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            otro => otro,
        })
        .collect()
}

/// Palabras de un nombre de tabla o columna (`lineas_pedido` → «lineas
/// pedido», `FechaAlta` → «fecha alta»).
fn palabras_de_nombre(n: &str) -> Vec<String> {
    let mut s = String::new();
    let mut anterior_minuscula = false;
    for c in n.chars() {
        if c.is_uppercase() && anterior_minuscula {
            s.push(' ');
        }
        anterior_minuscula = c.is_lowercase() || c.is_ascii_digit();
        s.push(if c == '_' || c == '-' || c == '.' { ' ' } else { c });
    }
    normalizar_texto(&s).split_whitespace().map(str::to_string).collect()
}

fn trocear(frase: &str) -> Vec<Palabra> {
    let mut v = Vec::new();
    let cs: Vec<char> = frase.chars().collect();
    let mut i = 0;
    let mut actual = String::new();
    let cerrar = |actual: &mut String, v: &mut Vec<Palabra>| {
        if !actual.is_empty() {
            let w = std::mem::take(actual);
            v.push(Palabra { norm: normalizar_texto(&w), orig: w, literal: false, usada: false });
        }
    };
    while i < cs.len() {
        let c = cs[i];
        let cierre = match c {
            '\'' => Some('\''),
            '"' => Some('"'),
            '«' => Some('»'),
            '“' => Some('”'),
            '‘' => Some('’'),
            _ => None,
        };
        // Comilla de apertura (no un apóstrofo dentro de una palabra).
        if let Some(fin) = cierre
            && actual.is_empty()
            && let Some(j) = cs[i + 1..].iter().position(|&x| x == fin)
        {
            cerrar(&mut actual, &mut v);
            let lit: String = cs[i + 1..i + 1 + j].iter().collect();
            v.push(Palabra { norm: normalizar_texto(&lit), orig: lit, literal: true, usada: false });
            i += j + 2;
            continue;
        }
        let entre_digitos = i > 0 && i + 1 < cs.len() && cs[i - 1].is_ascii_digit() && cs[i + 1].is_ascii_digit();
        if c.is_whitespace() {
            cerrar(&mut actual, &mut v);
        } else if (c == ',' || c == '.' || c == '/' || c == '-' || c == ':') && entre_digitos {
            actual.push(c);
        } else if c == ',' || c == ';' {
            cerrar(&mut actual, &mut v);
            v.push(Palabra { orig: ",".into(), norm: ",".into(), literal: false, usada: false });
        } else if matches!(c, '.' | '?' | '¿' | '!' | '¡' | '(' | ')' | ':') {
            cerrar(&mut actual, &mut v);
        } else if matches!(c, '<' | '>' | '=' | '!') {
            cerrar(&mut actual, &mut v);
            let mut op = c.to_string();
            if i + 1 < cs.len() && matches!(cs[i + 1], '=' | '>') {
                op.push(cs[i + 1]);
                i += 1;
            }
            v.push(Palabra { orig: op.clone(), norm: op, literal: false, usada: false });
        } else {
            actual.push(c);
        }
        i += 1;
    }
    cerrar(&mut actual, &mut v);
    v
}

/// Número escrito con cifras o con palabras (uno … cien, mil).
fn numero_palabra(s: &str) -> Option<u64> {
    if let Ok(n) = s.parse::<u64>() {
        return Some(n);
    }
    let n = match normalizar_texto(s).as_str() {
        "un" | "uno" | "una" => 1,
        "dos" => 2,
        "tres" => 3,
        "cuatro" => 4,
        "cinco" => 5,
        "seis" => 6,
        "siete" => 7,
        "ocho" => 8,
        "nueve" => 9,
        "diez" => 10,
        "once" => 11,
        "doce" => 12,
        "quince" => 15,
        "veinte" => 20,
        "veinticinco" => 25,
        "treinta" => 30,
        "cuarenta" => 40,
        "cincuenta" => 50,
        "cien" | "ciento" => 100,
        "doscientos" => 200,
        "quinientos" => 500,
        "mil" => 1000,
        _ => return None,
    };
    Some(n)
}

const ARTICULOS: &[&str] = &["el", "la", "los", "las", "lo", "un", "una", "unos", "unas", "todos", "todas", "cada"];
const RELLENO: &[&str] = &[
    "quiero", "querria", "quisiera", "me", "gustaria", "necesito", "podrias", "puedes", "por favor", "favor", "saber",
    "hola", "hazme", "haz", "dime", "decir", "se", "porfa", "porfavor",
];

/// Operadores de las condiciones (frase normalizada → operador). Los más
/// largos primero.
const OPERADORES: &[(&str, Operador)] = &[
    ("es mayor o igual que", Operador::MayorIgual),
    ("es mayor o igual a", Operador::MayorIgual),
    ("mayor o igual que", Operador::MayorIgual),
    ("mayor o igual a", Operador::MayorIgual),
    ("es menor o igual que", Operador::MenorIgual),
    ("es menor o igual a", Operador::MenorIgual),
    ("menor o igual que", Operador::MenorIgual),
    ("menor o igual a", Operador::MenorIgual),
    ("no es uno de", Operador::NoEn),
    ("no es una de", Operador::NoEn),
    ("no esta entre", Operador::NoEn),
    ("es uno de", Operador::En),
    ("es una de", Operador::En),
    ("es alguno de", Operador::En),
    ("es alguna de", Operador::En),
    ("esta en la lista", Operador::En),
    ("no esta vacio", Operador::NoEsNulo),
    ("no esta vacia", Operador::NoEsNulo),
    ("no es nulo", Operador::NoEsNulo),
    ("no es nula", Operador::NoEsNulo),
    ("no es igual a", Operador::Distinto),
    ("es distinto de", Operador::Distinto),
    ("es distinto a", Operador::Distinto),
    ("es diferente de", Operador::Distinto),
    ("es diferente a", Operador::Distinto),
    ("es mayor que", Operador::Mayor),
    ("es mayor de", Operador::Mayor),
    ("es menor que", Operador::Menor),
    ("es menor de", Operador::Menor),
    ("es igual a", Operador::Igual),
    ("esta vacio", Operador::EsNulo),
    ("esta vacia", Operador::EsNulo),
    ("es nulo", Operador::EsNulo),
    ("es nula", Operador::EsNulo),
    ("sin valor", Operador::EsNulo),
    ("en blanco", Operador::EsNulo),
    ("vacio", Operador::EsNulo),
    ("vacia", Operador::EsNulo),
    ("nulo", Operador::EsNulo),
    ("nula", Operador::EsNulo),
    ("tiene valor", Operador::NoEsNulo),
    ("empieza por", Operador::EmpiezaPor),
    ("empieza con", Operador::EmpiezaPor),
    ("comienza por", Operador::EmpiezaPor),
    ("comienza con", Operador::EmpiezaPor),
    ("termina en", Operador::TerminaEn),
    ("termina por", Operador::TerminaEn),
    ("termina con", Operador::TerminaEn),
    ("acaba en", Operador::TerminaEn),
    ("acaba por", Operador::TerminaEn),
    ("acaba con", Operador::TerminaEn),
    ("por encima de", Operador::Mayor),
    ("por debajo de", Operador::Menor),
    ("mayor que", Operador::Mayor),
    ("mayor de", Operador::Mayor),
    ("mas de", Operador::Mayor),
    ("mas que", Operador::Mayor),
    ("superior a", Operador::Mayor),
    ("despues de", Operador::Mayor),
    ("posterior a", Operador::Mayor),
    ("menor que", Operador::Menor),
    ("menor de", Operador::Menor),
    ("menos de", Operador::Menor),
    ("menos que", Operador::Menor),
    ("inferior a", Operador::Menor),
    ("antes de", Operador::Menor),
    ("anterior a", Operador::Menor),
    ("al menos", Operador::MayorIgual),
    ("como minimo", Operador::MayorIgual),
    ("desde", Operador::MayorIgual),
    ("como mucho", Operador::MenorIgual),
    ("como maximo", Operador::MenorIgual),
    ("hasta", Operador::MenorIgual),
    ("distinto de", Operador::Distinto),
    ("distinto a", Operador::Distinto),
    ("diferente de", Operador::Distinto),
    ("diferente a", Operador::Distinto),
    ("no es", Operador::Distinto),
    ("igual a", Operador::Igual),
    ("contiene", Operador::Contiene),
    ("incluye", Operador::Contiene),
    ("lleva", Operador::Contiene),
    ("entre", Operador::Entre),
    (">=", Operador::MayorIgual),
    ("<=", Operador::MenorIgual),
    ("<>", Operador::Distinto),
    ("!=", Operador::Distinto),
    (">", Operador::Mayor),
    ("<", Operador::Menor),
    ("=", Operador::Igual),
    ("es", Operador::Igual),
    ("sea", Operador::Igual),
    ("vale", Operador::Igual),
];

/// Formas verbales en plural o femenino que se tratan como la principal.
fn forma_base(w: &str) -> &str {
    match w {
        "son" | "sean" => "es",
        "estan" | "esten" => "esta",
        "empiezan" | "empiecen" => "empieza",
        "comienzan" => "comienza",
        "terminan" | "terminen" => "termina",
        "acaban" => "acaba",
        "contienen" | "contengan" | "contenga" => "contiene",
        "incluyen" | "incluya" => "incluye",
        "llevan" | "lleve" => "lleva",
        "tienen" | "tenga" | "tengan" => "tiene",
        "valen" | "valga" => "vale",
        "mayores" => "mayor",
        "menores" => "menor",
        "superiores" => "superior",
        "inferiores" => "inferior",
        "distintos" | "distinta" | "distintas" => "distinto",
        "diferentes" => "diferente",
        "vacios" | "vacias" => "vacio",
        "nulos" | "nulas" => "nulo",
        "posteriores" => "posterior",
        "anteriores" => "anterior",
        otro => otro,
    }
}

struct Interprete<'c> {
    cat: &'c Catalogo,
    /// Tabla principal, una vez encontrada.
    principal: Option<&'c TablaCat>,
    p: Vec<Palabra>,
    avisos: Vec<String>,
    /// Calidad de las coincidencias (para la confianza).
    puntos: u32,
    max_puntos: u32,
}

/// Coincidencia de un nombre con unas palabras: 100 exacta, 90 con
/// singular/plural, 85 todo junto, 60 en el comentario.
fn coincide(palabras: &[&str], nombre: &str, comentario: Option<&str>) -> Option<u32> {
    if palabras.is_empty() {
        return None;
    }
    let nw = palabras_de_nombre(nombre);
    if nw.iter().map(String::as_str).eq(palabras.iter().copied()) {
        return Some(100);
    }
    if nw.len() == palabras.len() && nw.iter().zip(palabras).all(|(a, b)| misma_palabra(a, b)) {
        return Some(90);
    }
    let junto: String = palabras.concat();
    if junto.len() >= 3 && misma_palabra(&junto, &nw.concat()) {
        return Some(85);
    }
    if let Some(c) = comentario {
        let c = normalizar_texto(c);
        let frase = palabras.join(" ");
        if frase.len() >= 4 && c.split(|x: char| !x.is_alphanumeric()).collect::<Vec<_>>().windows(palabras.len()).any(|w| {
            w.iter().zip(palabras).all(|(a, b)| misma_palabra(a, b))
        }) {
            return Some(60);
        }
    }
    None
}

impl<'c> Interprete<'c> {
    fn norm(&self, i: usize) -> &str {
        self.p.get(i).map(|x| x.norm.as_str()).unwrap_or("")
    }

    fn usar(&mut self, r: std::ops::Range<usize>) {
        for i in r {
            if let Some(x) = self.p.get_mut(i) {
                x.usada = true;
            }
        }
    }

    /// ¿Empieza en `i` la secuencia de palabras `frase`? Devuelve su largo.
    fn encaja(&self, i: usize, frase: &str) -> Option<usize> {
        let ws: Vec<&str> = frase.split(' ').collect();
        for (k, w) in ws.iter().enumerate() {
            let x = self.p.get(i + k)?;
            if x.literal || forma_base(&x.norm) != *w {
                return None;
            }
        }
        Some(ws.len())
    }

    /// Texto original de un tramo, sin comas ni «y»/«o» en los extremos.
    fn texto(&self, r: std::ops::Range<usize>) -> String {
        let mut v: Vec<&Palabra> = self.p[r.start.min(self.p.len())..r.end.min(self.p.len())].iter().collect();
        while v.last().is_some_and(|x| !x.literal && matches!(x.norm.as_str(), "," | "y" | "o")) {
            v.pop();
        }
        while v.first().is_some_and(|x| !x.literal && x.norm == ",") {
            v.remove(0);
        }
        v.iter().map(|x| x.orig.as_str()).collect::<Vec<_>>().join(" ")
    }

    fn interpretar(mut self) -> Result<Interpretacion> {
        let n = self.p.len();
        let mut i = 0;
        // Relleno inicial.
        while i < n && (RELLENO.contains(&self.norm(i)) || self.norm(i) == "por" && self.norm(i + 1) == "favor") {
            let largo = if self.norm(i) == "por" { 2 } else { 1 };
            self.usar(i..i + largo);
            i += largo;
        }
        // Verbo.
        let (mut accion, largo) = match (self.norm(i), self.norm(i + 1)) {
            ("cuantos" | "cuantas" | "contar" | "cuenta" | "cuente" | "cuentame" | "count", _) => (Some(Accion::Contar), 1),
            ("numero" | "cantidad", "de") => (Some(Accion::Contar), 2),
            ("sumar" | "suma" | "sumame" | "total", "de") => (Some(Accion::Sumar), 2),
            ("sumar" | "suma" | "sumame" | "total", _) => (Some(Accion::Sumar), 1),
            ("media" | "promedio" | "promediar", "de") => (Some(Accion::Media), 2),
            ("media" | "promedio" | "promediar", _) => (Some(Accion::Media), 1),
            ("maximo" | "maxima" | "max" | "mayor", "de") => (Some(Accion::Maximo), 2),
            ("maximo" | "maxima" | "max" | "mayor", _) => (Some(Accion::Maximo), 1),
            ("minimo" | "minima" | "min" | "menor", "de") => (Some(Accion::Minimo), 2),
            ("minimo" | "minima" | "min" | "menor", _) => (Some(Accion::Minimo), 1),
            (
                "ver" | "mostrar" | "muestra" | "muestrame" | "muestreme" | "listar" | "lista" | "listame" | "listado" | "dame"
                | "obtener" | "obten" | "buscar" | "busca" | "buscame" | "consultar" | "consulta" | "sacar" | "saca" | "sacame"
                | "ensename" | "ensena" | "ensenar" | "traer" | "trae" | "traeme" | "seleccionar" | "selecciona",
                _,
            ) => (Some(Accion::Ver), 1),
            _ => (None, 0),
        };
        let verbo_reconocido = accion.is_some();
        self.usar(i..i + largo);
        i += largo;
        // «cuántos pedidos hay» → «hay» sobra.
        for k in i..n {
            if matches!(self.norm(k), "hay" | "existen" | "tenemos" | "tengo") {
                self.usar(k..k + 1);
            }
        }
        // Dirección del orden.
        let mut direccion: Option<bool> = None;
        let mut por_fecha = false;
        for k in i..n {
            for (f, desc, fecha) in [
                ("de mayor a menor", true, false),
                ("de menor a mayor", false, false),
                ("descendente", true, false),
                ("descendentemente", true, false),
                ("ascendente", false, false),
                ("al reves", true, false),
                ("mas recientes", true, true),
                ("mas nuevos", true, true),
                ("mas nuevas", true, true),
                ("mas antiguos", false, true),
                ("mas antiguas", false, true),
            ] {
                if !self.p[k].usada
                    && let Some(l) = self.encaja(k, f)
                {
                    direccion = Some(desc);
                    por_fecha |= fecha;
                    self.usar(k..k + l);
                }
            }
        }
        // Límite.
        let mut limite = None;
        let mut ultimos = false;
        for k in i..n {
            if self.p[k].usada {
                continue;
            }
            let w = |d: usize| self.norm(k + d).to_string();
            let unidad_tiempo = |s: &str| matches!(s, "dias" | "dia" | "semanas" | "semana" | "meses" | "mes" | "anos" | "ano");
            let es_primeros = |s: &str| matches!(s, "primeros" | "primeras" | "mejores" | "ultimos" | "ultimas");
            let mut r: Option<(usize, u64, bool)> = None;
            if matches!(w(0).as_str(), "los" | "las") && es_primeros(&w(1)) && let Some(x) = numero_palabra(&w(2)) && !unidad_tiempo(&w(3)) {
                r = Some((3, x, w(1).starts_with("ultim")));
            } else if es_primeros(&w(0)) && let Some(x) = numero_palabra(&w(1)) && !unidad_tiempo(&w(2)) {
                r = Some((2, x, w(0).starts_with("ultim")));
            } else if matches!(w(0).as_str(), "los" | "las") && let Some(x) = numero_palabra(&w(1)) && es_primeros(&w(2)) {
                r = Some((3, x, w(2).starts_with("ultim")));
            } else if let Some(x) = numero_palabra(&w(0)) && es_primeros(&w(1)) && w(0).chars().all(|c| c.is_ascii_digit()) {
                r = Some((2, x, w(1).starts_with("ultim")));
            } else if matches!(w(0).as_str(), "top" | "limite" | "solo" | "solamente") && let Some(x) = numero_palabra(&w(1)) && !unidad_tiempo(&w(2)) {
                r = Some((2, x, false));
            }
            if let Some((l, x, u)) = r {
                limite = Some(x);
                ultimos = u;
                self.usar(k..k + l);
                break;
            }
        }
        // «ordenado por …»
        let mut orden_frase: Option<std::ops::Range<usize>> = None;
        for k in i..n {
            if !self.p[k].usada
                && matches!(self.norm(k), "ordenado" | "ordenados" | "ordenada" | "ordenadas" | "ordenar" | "ordena" | "ordenalos" | "orden" | "ordenalo")
                && self.norm(k + 1) == "por"
            {
                let fin = (k + 2..n).find(|&j| self.p[j].usada || es_marcador_condicion(self.norm(j)) || self.norm(j) == ",").unwrap_or(n);
                self.usar(k..k + 2);
                orden_frase = Some(k + 2..fin);
                self.usar(k + 2..fin);
                break;
            }
        }
        // Cabeza y condiciones.
        let libres: Vec<usize> = (i..n).filter(|&k| !self.p[k].usada).collect();
        let corte = libres.iter().copied().find(|&k| es_marcador_condicion(self.norm(k)) && k > i);
        let fin_cabeza = corte.unwrap_or(n);
        let mut cabeza: Vec<usize> = libres.iter().copied().filter(|&k| k < fin_cabeza).collect();
        // Fecha relativa al final de la cabeza («pedidos de hoy»).
        let mut fecha_implicita: Option<(std::ops::Range<usize>, String)> = None;
        if corte.is_none() {
            for desde in 0..cabeza.len() {
                let r = cabeza[desde]..cabeza[cabeza.len() - 1] + 1;
                let t = self.texto(r.clone());
                if fecha_relativa(&t).is_some() {
                    let ini = if desde > 0 && matches!(self.norm(cabeza[desde - 1]), "de" | "del" | "en" | "creados" | "creadas") {
                        cabeza[desde - 1]
                    } else {
                        r.start
                    };
                    fecha_implicita = Some((r, t));
                    cabeza.retain(|&k| k < ini);
                    break;
                }
            }
        }
        // «por …» en la cabeza: agrupación.
        let pos_por = cabeza.iter().position(|&k| self.norm(k) == "por");
        let (principal_ix, grupo_ix): (Vec<usize>, Vec<usize>) = match pos_por {
            Some(p) => (cabeza[..p].to_vec(), cabeza[p + 1..].to_vec()),
            None => (cabeza.clone(), Vec::new()),
        };
        if let Some(p) = pos_por {
            self.usar(cabeza[p]..cabeza[p] + 1);
        }
        // Tabla principal y campos.
        let (tabla, campos_ix, distintos) = self.tabla_y_campos(&principal_ix)?;
        self.principal = Some(tabla);
        let principal = tabla.tabla.clone();
        let mut campos = Vec::new();
        for trozo in partir_por_y(&self.p, &campos_ix) {
            match self.campo(&trozo, tabla) {
                Some(c) => campos.push(c),
                None => self.avisos.push(format!("no encuentro el campo «{}»", self.texto_ix(&trozo))),
            }
        }
        if distintos && accion == Some(Accion::Contar) {
            accion = Some(Accion::ContarDistintos);
        }
        let mut agrupar_por = Vec::new();
        for trozo in partir_por_y(&self.p, &grupo_ix) {
            match self.campo(&trozo, tabla) {
                Some(c) => agrupar_por.push(c),
                None => self.avisos.push(format!("no encuentro el campo «{}» para agrupar", self.texto_ix(&trozo))),
            }
        }
        // «total de pedidos» sin campo numérico: es contar.
        let mut accion = accion.unwrap_or(Accion::Ver);
        if accion == Accion::Sumar && campos.is_empty() {
            accion = Accion::Contar;
        }
        // Condiciones.
        let mut donde = Vec::new();
        if let Some(c) = corte {
            let sin = self.norm(c) == "sin";
            if !sin {
                self.usar(c..c + 1);
            }
            // Las condiciones se analizan sobre las palabras que quedan, sin
            // las ya usadas (dirección, límite, orden).
            let ix: Vec<usize> = (if sin { c } else { c + 1 }..n).filter(|&k| !self.p[k].usada).collect();
            let mut hijo = Interprete {
                cat: self.cat,
                principal: Some(tabla),
                p: ix.iter().map(|&k| self.p[k].clone()).collect(),
                avisos: Vec::new(),
                puntos: 0,
                max_puntos: 0,
            };
            let todo: Vec<usize> = (0..ix.len()).collect();
            hijo.condiciones(&todo, tabla, &mut donde);
            for (j, &k) in ix.iter().enumerate() {
                self.p[k].usada |= hijo.p[j].usada;
            }
            self.avisos.extend(hijo.avisos);
            self.puntos += hijo.puntos;
            self.max_puntos += hijo.max_puntos;
        }
        if let Some((r, t)) = fecha_implicita {
            match self.columna_fecha(tabla) {
                Some(campo) => {
                    self.usar(r.start.saturating_sub(1)..r.end);
                    donde.push(CondicionGuiada { campo, operador: Operador::Igual, valores: vec![limpiar_fecha(&t)] });
                }
                None => self.avisos.push(format!("no hay ninguna columna de fecha para «{t}»")),
            }
        }
        // Orden.
        let mut ordenar = None;
        if let Some(r) = orden_frase {
            let ix: Vec<usize> = r.collect();
            match self.campo(&ix, tabla) {
                Some(c) => ordenar = Some((Some(c), direccion.unwrap_or(false))),
                None => self.avisos.push(format!("no encuentro el campo «{}» para ordenar", self.texto_ix(&ix))),
            }
        } else if por_fecha {
            ordenar = Some((self.columna_fecha(tabla), direccion.unwrap_or(true)));
        } else if let Some(d) = direccion {
            ordenar = Some((None, d));
        } else if ultimos {
            ordenar = Some((self.columna_fecha(tabla), true));
        } else if limite.is_some() && accion != Accion::Ver && !agrupar_por.is_empty() {
            // «los 10 primeros» con un recuento por grupos: los mayores.
            ordenar = Some((None, true));
        }
        let peticion = PeticionGuiada { accion, de: principal, campos, donde, agrupar_por, ordenar, limite };
        // Lo que no se ha usado.
        let mut ignorado = Vec::new();
        let mut trozo: Vec<&str> = Vec::new();
        let mut sin_usar = 0;
        let mut con_contenido = 0;
        for x in &self.p {
            let vacia = ARTICULOS.contains(&x.norm.as_str()) || matches!(x.norm.as_str(), "," | "de" | "del" | "y" | "a" | "en" | "que");
            if !vacia {
                con_contenido += 1;
            }
            if x.usada || vacia && trozo.is_empty() {
                if !trozo.is_empty() {
                    ignorado.push(trozo.join(" "));
                    trozo.clear();
                }
                continue;
            }
            if !vacia {
                sin_usar += 1;
            }
            trozo.push(&x.orig);
        }
        if !trozo.is_empty() {
            ignorado.push(trozo.join(" "));
        }
        ignorado.extend(self.avisos.iter().cloned());
        let calidad = if self.max_puntos == 0 { 100 } else { self.puntos * 100 / self.max_puntos };
        let cubierto = if con_contenido == 0 { 100 } else { 100 - (sin_usar * 100 / con_contenido) as u32 };
        let mut confianza = (calidad * 6 + cubierto * 4) / 10;
        if !verbo_reconocido {
            confianza = confianza.saturating_sub(15);
        }
        confianza = confianza.saturating_sub(20 * self.avisos.len() as u32);
        let entendido = describir(&peticion);
        Ok(Interpretacion { peticion, entendido, ignorado, confianza: confianza.min(100) as u8 })
    }

    fn texto_ix(&self, ix: &[usize]) -> String {
        ix.iter().map(|&k| self.p[k].orig.as_str()).collect::<Vec<_>>().join(" ")
    }

    /// Tabla principal: la que mejor encaja con el final de la cabeza;
    /// lo de delante son los campos («nombre y email de clientes»).
    fn tabla_y_campos(&mut self, ix: &[usize]) -> Result<(&'c TablaCat, Vec<usize>, bool)> {
        let mut mejor: Option<(u32, usize, usize, &'c TablaCat)> = None;
        // Prueba cada tramo contiguo [a, b) de la cabeza.
        for a in 0..ix.len() {
            for b in a + 1..=ix.len().min(a + 4) {
                let ws: Vec<&str> =
                    ix[a..b].iter().map(|&k| self.p[k].norm.as_str()).filter(|w| !ARTICULOS.contains(w)).collect();
                // «de» solo dentro del tramo («líneas de pedido»).
                if ws.is_empty()
                    || ws.iter().any(|w| matches!(*w, "y" | ","))
                    || matches!(ws[0], "de" | "del")
                    || matches!(ws[ws.len() - 1], "de" | "del")
                {
                    continue;
                }
                let ws: Vec<&str> = ws.into_iter().filter(|w| !matches!(*w, "de" | "del")).collect();
                for t in &self.cat.tablas {
                    if let Some(s) = coincide(&ws, &t.tabla.nombre, t.comentario.as_deref()) {
                        // Mejor cuanto más al final y más larga; las del esquema
                        // por defecto ganan en empate.
                        let defecto = u32::from(t.tabla.esquema == self.cat.esquema_por_defecto);
                        let puntos = s * 10 + (b - a) as u32 * 5 + b as u32 * 2 + defecto;
                        if mejor.as_ref().is_none_or(|m| puntos > m.0) {
                            mejor = Some((puntos, a, b, t));
                        }
                    }
                }
            }
        }
        let Some((puntos, a, b, t)) = mejor else {
            let texto = self.texto_ix(ix);
            return Err(Error::FraseNoEntendida(if texto.is_empty() {
                "no se dice de qué tabla".into()
            } else {
                format!("no encuentro ninguna tabla en «{texto}»")
            }));
        };
        self.puntos += puntos / 10;
        self.max_puntos += 100;
        for &k in &ix[a..b] {
            self.p[k].usada = true;
        }
        // Campos: lo de antes, sin el «de» final; «distintos» marca contar
        // sin repetir.
        let mut campos: Vec<usize> = ix[..a].to_vec();
        while campos.last().is_some_and(|&k| matches!(self.norm(k), "de" | "del") || ARTICULOS.contains(&self.norm(k))) {
            let k = campos.pop().unwrap_or_default();
            self.p[k].usada = true;
        }
        let mut distintos = false;
        campos.retain(|&k| {
            if matches!(self.p[k].norm.as_str(), "distintos" | "distintas" | "diferentes") {
                distintos = true;
                self.p[k].usada = true;
                false
            } else {
                true
            }
        });
        // Lo que va detrás de la tabla en la cabeza (sin usar) se intenta
        // como campos también: «pedidos y su total».
        for &k in &ix[b..] {
            if !self.p[k].usada && !ARTICULOS.contains(&self.norm(k)) {
                campos.push(k);
            }
        }
        Ok((t, campos, distintos))
    }

    /// Campo a partir de unas palabras: «país del cliente», «total».
    fn campo(&mut self, ix: &[usize], principal: &'c TablaCat) -> Option<CampoGuiado> {
        let ix: Vec<usize> = ix.iter().copied().filter(|&k| !ARTICULOS.contains(&self.norm(k)) && self.norm(k) != ",").collect();
        if ix.is_empty() {
            return None;
        }
        let ws: Vec<String> = ix.iter().map(|&k| self.p[k].norm.clone()).collect();
        // «columna de/del tabla»
        for (pos, w) in ws.iter().enumerate() {
            if (w == "de" || w == "del") && pos > 0 && pos + 1 < ws.len() {
                let col: Vec<&str> = ws[..pos].iter().map(String::as_str).collect();
                let tab: Vec<&str> = ws[pos + 1..].iter().map(String::as_str).filter(|w| !ARTICULOS.contains(w)).collect();
                let tablas = self.tablas_por_cercania(principal);
                for t in tablas {
                    if coincide(&tab, &t.tabla.nombre, t.comentario.as_deref()).is_some()
                        && let Some((c, s)) = mejor_columna(t, &col)
                    {
                        self.puntos += s;
                        self.max_puntos += 100;
                        self.usar_ix(&ix);
                        return Some(CampoGuiado { tabla: t.tabla.clone(), columna: c });
                    }
                }
            }
        }
        let todas: Vec<&str> = ws.iter().map(String::as_str).filter(|w| *w != "de" && *w != "del").collect();
        for t in self.tablas_por_cercania(principal) {
            if let Some((c, s)) = mejor_columna(t, &todas) {
                self.puntos += s;
                self.max_puntos += 100;
                self.usar_ix(&ix);
                return Some(CampoGuiado { tabla: t.tabla.clone(), columna: c });
            }
        }
        // Una tabla relacionada por su nombre («por categoría»): su columna
        // descriptiva.
        for t in self.tablas_por_cercania(principal) {
            if let Some(s) = coincide(&todas, &t.tabla.nombre, t.comentario.as_deref())
                && let Some(c) = columna_descriptiva(t)
            {
                self.puntos += s * 8 / 10;
                self.max_puntos += 100;
                self.usar_ix(&ix);
                return Some(CampoGuiado { tabla: t.tabla.clone(), columna: c });
            }
        }
        self.max_puntos += 100;
        None
    }

    fn usar_ix(&mut self, ix: &[usize]) {
        for &k in ix {
            self.p[k].usada = true;
        }
    }

    /// La tabla principal y las que se alcanzan por claves foráneas, de más
    /// cerca a más lejos (hasta tres saltos).
    fn tablas_por_cercania(&self, principal: &'c TablaCat) -> Vec<&'c TablaCat> {
        let mut v: Vec<&'c TablaCat> = vec![principal];
        let mut i = 0;
        while i < v.len() && v.len() < 64 {
            let t = v[i];
            let mut nuevas: Vec<&'c TablaCat> = Vec::new();
            for f in &t.foraneas {
                if let Some(m) = self.cat.tabla(f.destino.esquema.as_deref(), &f.destino.nombre) {
                    nuevas.push(m);
                }
            }
            for otra in &self.cat.tablas {
                if otra.foraneas.iter().any(|f| f.destino == t.tabla) {
                    nuevas.push(otra);
                }
            }
            for n in nuevas {
                if !v.iter().any(|x| x.tabla == n.tabla) {
                    v.push(n);
                }
            }
            i += 1;
            if i > 12 {
                break;
            }
        }
        v
    }

    /// Primera columna de fecha de la tabla (las que se llaman «fecha…» o
    /// «creado…» primero).
    fn columna_fecha(&self, t: &TablaCat) -> Option<CampoGuiado> {
        let fechas: Vec<&ColumnaCat> = t.columnas.iter().filter(|c| es_tipo_fecha(&c.tipo)).collect();
        let por_nombre = |c: &ColumnaCat| {
            let n = normalizar_texto(&c.nombre);
            n.starts_with("fecha") || n.starts_with("creado") || n.starts_with("creada") || n.starts_with("created") || n.contains("fecha")
        };
        let c = fechas.iter().copied().find(|c| por_nombre(c)).or(fechas.first().copied()).or_else(|| {
            t.columnas.iter().find(|c| normalizar_texto(&c.nombre).starts_with("fecha"))
        })?;
        Some(CampoGuiado { tabla: t.tabla.clone(), columna: c.nombre.clone() })
    }

    /// Operador en `k`: (operador, largo).
    fn operador_en(&self, k: usize) -> Option<(Operador, usize)> {
        // «en los últimos 7 días» no es un operador.
        for (f, op) in OPERADORES {
            if let Some(l) = self.encaja(k, f) {
                return Some((*op, l));
            }
        }
        None
    }

    /// ¿Empieza una condición nueva en `k`? Sí si unas pocas palabras desde
    /// `k` son un campo y les sigue un operador, o si es una fecha relativa.
    fn empieza_condicion(&self, k: usize, fin: usize) -> bool {
        let Some(principal) = self.principal else {
            return false;
        };
        if (k + 1..=fin).any(|e| fecha_relativa(&self.texto(k..e)).is_some()) {
            return true;
        }
        let tablas = self.tablas_por_cercania(principal);
        for q in k + 1..fin.min(k + 6) {
            if self.operador_en(q).is_none() {
                continue;
            }
            let ws: Vec<&str> = (k..q)
                .map(|j| self.norm(j))
                .filter(|w| !ARTICULOS.contains(w) && !matches!(*w, "que" | "cuyo" | "cuya" | "de" | "del"))
                .collect();
            if !ws.is_empty() && tablas.iter().any(|t| mejor_columna(t, &ws).is_some()) {
                return true;
            }
        }
        false
    }

    fn condiciones(&mut self, ix: &[usize], principal: &'c TablaCat, donde: &mut Vec<CondicionGuiada>) {
        let Some(&primero) = ix.first() else {
            return;
        };
        let fin = ix.last().map(|x| x + 1).unwrap_or(primero);
        let mut k = primero;
        while k < fin {
            while k < fin && (matches!(self.norm(k), "y" | "," | "que" | "donde" | "con" | "cuyo" | "cuya" | "cuyos" | "cuyas") || ARTICULOS.contains(&self.norm(k))) {
                self.usar(k..k + 1);
                k += 1;
            }
            if k < fin && self.norm(k) == "o" {
                self.avisos.push("las condiciones unidas con «o» no se aplican (solo «y»)".into());
                self.usar(k..k + 1);
                k += 1;
                continue;
            }
            if k >= fin {
                break;
            }
            // «sin email»: el campo está vacío.
            if self.norm(k) == "sin" {
                let fin_campo = (k + 1..fin).find(|&j| matches!(self.norm(j), "y" | "," | "o" | "con" | "sin")).unwrap_or(fin);
                let ix: Vec<usize> = (k + 1..fin_campo).filter(|&j| !ARTICULOS.contains(&self.norm(j))).collect();
                self.usar(k..k + 1);
                match self.campo(&ix, principal) {
                    Some(campo) => donde.push(CondicionGuiada { campo, operador: Operador::EsNulo, valores: vec![] }),
                    None => self.avisos.push(format!("no encuentro el campo «{}»", self.texto(k + 1..fin_campo))),
                }
                k = fin_campo;
                continue;
            }
            // Busca el operador.
            let mut op = None;
            for q in k + 1..fin {
                if let Some((o, l)) = self.operador_en(q) {
                    op = Some((q, o, l));
                    break;
                }
            }
            // Fecha relativa sin operador: «fecha de hoy», «creados este mes».
            let mut fecha = None;
            for q in k..fin {
                let hasta = (q + 1..=fin).rev().find(|&e| fecha_relativa(&self.texto(q..e)).is_some());
                if let Some(e) = hasta {
                    fecha = Some((q, e));
                    break;
                }
            }
            let (campo_fin, operador, valores, siguiente) = match (op, fecha) {
                (Some((q, o, l)), f) if f.is_none_or(|(fq, _)| q < fq) => {
                    let (valores, sig) = self.valores(o, q + l, fin);
                    (q, o, valores, sig)
                }
                (_, Some((q, e))) => {
                    let mut campo_fin = q;
                    while campo_fin > k && matches!(self.norm(campo_fin - 1), "de" | "del" | "en" | "es" | "sea" | "fue") {
                        campo_fin -= 1;
                    }
                    self.usar(campo_fin..q);
                    (campo_fin, Operador::Igual, vec![limpiar_fecha(&self.texto(q..e))], e)
                }
                _ => {
                    // «país España»: el campo y después el valor.
                    let mut hecho = None;
                    for q in (k + 1..fin).rev() {
                        let ix: Vec<usize> = (k..q).collect();
                        let ws: Vec<&str> = ix.iter().map(|&j| self.norm(j)).collect();
                        if self.tablas_por_cercania(principal).iter().any(|t| mejor_columna(t, &ws).is_some()) {
                            hecho = Some(q);
                            break;
                        }
                    }
                    match hecho {
                        Some(q) => {
                            let fin_valor = (q..fin).find(|&j| matches!(self.norm(j), "y" | ",") && self.empieza_condicion(j + 1, fin)).unwrap_or(fin);
                            (q, Operador::Igual, vec![self.texto(q..fin_valor)], fin_valor)
                        }
                        None => {
                            self.avisos.push(format!("no entiendo la condición «{}»", self.texto(k..fin)));
                            self.max_puntos += 100;
                            break;
                        }
                    }
                }
            };
            let mut fin_nombre = campo_fin;
            while fin_nombre > k && matches!(self.norm(fin_nombre - 1), "que" | "cuyo" | "cuya" | "cuyos" | "cuyas" | "donde") {
                fin_nombre -= 1;
            }
            self.usar(fin_nombre..campo_fin);
            let ix_campo: Vec<usize> = (k..fin_nombre).filter(|&j| !ARTICULOS.contains(&self.norm(j))).collect();
            let campo = if ix_campo.is_empty() {
                self.columna_fecha(principal).filter(|_| valores.len() == 1 && fecha_relativa(&valores[0]).is_some())
            } else {
                self.campo(&ix_campo, principal)
            };
            self.usar(campo_fin..siguiente);
            match campo {
                Some(campo) => donde.push(CondicionGuiada { campo, operador, valores }),
                None => self.avisos.push(format!("no encuentro el campo «{}»", self.texto(k..campo_fin))),
            }
            k = siguiente;
        }
    }

    /// Valores de una condición a partir de `desde`. Devuelve los valores y
    /// dónde sigue la frase.
    fn valores(&mut self, op: Operador, desde: usize, fin: usize) -> (Vec<String>, usize) {
        match op {
            Operador::EsNulo | Operador::NoEsNulo => (Vec::new(), desde),
            Operador::Entre => {
                let y = (desde..fin).find(|&j| self.norm(j) == "y").unwrap_or(fin);
                let fin2 = (y + 1..fin).find(|&j| matches!(self.norm(j), "y" | "," | "o") && self.empieza_condicion(j + 1, fin)).unwrap_or(fin);
                (vec![self.texto(desde..y), self.texto((y + 1).min(fin2)..fin2)], fin2)
            }
            Operador::En | Operador::NoEn => {
                let mut v = Vec::new();
                let mut ini = desde;
                let mut j = desde;
                while j < fin {
                    if matches!(self.norm(j), "," | "y" | "o") {
                        if j > ini {
                            v.push(self.texto(ini..j));
                        }
                        if self.empieza_condicion(j + 1, fin) {
                            return (v, j);
                        }
                        ini = j + 1;
                    }
                    j += 1;
                }
                if fin > ini {
                    v.push(self.texto(ini..fin));
                }
                (v, fin)
            }
            _ => {
                let fin_valor = (desde..fin)
                    .find(|&j| matches!(self.norm(j), "y" | "," | "o") && self.empieza_condicion(j + 1, fin))
                    .unwrap_or(fin);
                // «es a o b»: lista.
                let partes: Vec<usize> = (desde..fin_valor).filter(|&j| self.norm(j) == "o" && !self.p[j].literal).collect();
                if op == Operador::Igual && !partes.is_empty() {
                    let mut v = Vec::new();
                    let mut ini = desde;
                    for p in partes {
                        v.push(self.texto(ini..p));
                        ini = p + 1;
                    }
                    v.push(self.texto(ini..fin_valor));
                    return (v, fin_valor);
                }
                let mut desde = desde;
                // «mayor que 100 euros»: quita unidades frecuentes.
                let mut hasta = fin_valor;
                while hasta > desde + 1 && matches!(self.norm(hasta - 1), "euros" | "eur" | "€" | "unidades" | "dolares" | "%") {
                    hasta -= 1;
                }
                while desde < hasta && ARTICULOS.contains(&self.norm(desde)) && hasta - desde > 1 {
                    desde += 1;
                }
                (vec![self.texto(desde..hasta)], fin_valor)
            }
        }
    }
}

/// Fecha relativa sin las palabras de enlace del principio («de este
/// mes» → «este mes»).
fn limpiar_fecha(t: &str) -> String {
    let mut ws: Vec<&str> = t.split_whitespace().collect();
    while ws.len() > 1 && matches!(normalizar_texto(ws[0]).as_str(), "de" | "del" | "en" | "el" | "la" | "los" | "las") {
        ws.remove(0);
    }
    ws.join(" ")
}

/// ¿Son la misma palabra (o singular y plural)?
fn misma_palabra(a: &str, b: &str) -> bool {
    a == b || singular(a) == b || a == singular(b) || singular(a) == singular(b)
}

/// ¿Esta palabra separa la tabla de las condiciones?
fn es_marcador_condicion(w: &str) -> bool {
    matches!(w, "donde" | "cuyo" | "cuya" | "cuyos" | "cuyas" | "con" | "que" | "si" | "where" | "teniendo" | "siempre" | "sin")
}

/// Trozos separados por «y» o comas.
fn partir_por_y(p: &[Palabra], ix: &[usize]) -> Vec<Vec<usize>> {
    let mut v = Vec::new();
    let mut actual = Vec::new();
    for &k in ix {
        if matches!(p[k].norm.as_str(), "y" | ",") && !p[k].literal {
            if !actual.is_empty() {
                v.push(std::mem::take(&mut actual));
            }
        } else {
            actual.push(k);
        }
    }
    if !actual.is_empty() {
        v.push(actual);
    }
    v
}

/// Columna que describe una fila para una persona: nombre, título,
/// descripción… o la primera de texto que no sea clave.
fn columna_descriptiva(t: &TablaCat) -> Option<String> {
    let preferidas = ["nombre", "name", "titulo", "title", "descripcion", "description", "etiqueta", "codigo"];
    for p in preferidas {
        if let Some(c) = t.columnas.iter().find(|c| normalizar_texto(&c.nombre) == p) {
            return Some(c.nombre.clone());
        }
    }
    t.columnas
        .iter()
        .find(|c| !c.en_clave_primaria && {
            let ty = c.tipo.to_lowercase();
            ty.contains("char") || ty.contains("text")
        })
        .map(|c| c.nombre.clone())
}

/// Columna de la tabla que mejor encaja con las palabras.
fn mejor_columna(t: &TablaCat, ws: &[&str]) -> Option<(String, u32)> {
    let ws: Vec<&str> = ws.iter().copied().filter(|w| !ARTICULOS.contains(w)).collect();
    t.columnas
        .iter()
        .filter_map(|c| coincide(&ws, &c.nombre, c.comentario.as_deref()).map(|s| (c.nombre.clone(), s)))
        .max_by_key(|(_, s)| *s)
}

/// Descripción en español de una petición.
pub fn describir(p: &PeticionGuiada) -> String {
    let campo = |c: &CampoGuiado| {
        if c.tabla.nombre == p.de.nombre { c.columna.clone() } else { format!("{} de {}", c.columna, c.tabla.nombre) }
    };
    let lista = |v: Vec<String>| match v.len() {
        0 => String::new(),
        1 => v[0].clone(),
        _ => format!("{} y {}", v[..v.len() - 1].join(", "), v[v.len() - 1]),
    };
    let campos = lista(p.campos.iter().map(campo).collect());
    let mut s = match p.accion {
        Accion::Ver if campos.is_empty() => format!("Ver {}", p.de.nombre),
        Accion::Ver => format!("Ver {campos} de {}", p.de.nombre),
        Accion::Contar => format!("Contar {}", p.de.nombre),
        Accion::ContarDistintos => format!("Contar los valores distintos de {campos} en {}", p.de.nombre),
        Accion::Sumar => format!("Sumar {campos} de {}", p.de.nombre),
        Accion::Media => format!("Calcular la media de {campos} de {}", p.de.nombre),
        Accion::Maximo => format!("Buscar el máximo de {campos} de {}", p.de.nombre),
        Accion::Minimo => format!("Buscar el mínimo de {campos} de {}", p.de.nombre),
    };
    if !p.agrupar_por.is_empty() {
        s.push_str(&format!(" por {}", lista(p.agrupar_por.iter().map(campo).collect())));
    }
    if !p.donde.is_empty() {
        let conds: Vec<String> = p
            .donde
            .iter()
            .map(|c| {
                let v = &c.valores;
                let uno = v.first().cloned().unwrap_or_default();
                let que = match c.operador {
                    Operador::Igual if v.len() > 1 => format!("es {}", lista(v.clone()).replace(" y ", " o ")),
                    Operador::Igual if fecha_relativa(&uno).is_some() => format!("es de {uno}"),
                    Operador::Igual => format!("es {uno}"),
                    Operador::Distinto => format!("no es {uno}"),
                    Operador::Menor => format!("es menor que {uno}"),
                    Operador::MenorIgual => format!("es como mucho {uno}"),
                    Operador::Mayor => format!("es mayor que {uno}"),
                    Operador::MayorIgual => format!("es al menos {uno}"),
                    Operador::Contiene => format!("contiene «{uno}»"),
                    Operador::EmpiezaPor => format!("empieza por «{uno}»"),
                    Operador::TerminaEn => format!("termina en «{uno}»"),
                    Operador::Como => format!("se parece a «{uno}»"),
                    Operador::En => format!("es uno de {}", lista(v.clone())),
                    Operador::NoEn => format!("no es ninguno de {}", lista(v.clone())),
                    Operador::Entre => format!("está entre {} y {}", uno, v.get(1).cloned().unwrap_or_default()),
                    Operador::EsNulo => "está vacío".into(),
                    Operador::NoEsNulo => "no está vacío".into(),
                };
                format!("{} {que}", campo(&c.campo))
            })
            .collect();
        s.push_str(&format!(", donde {}", conds.join(" y ")));
    }
    if let Some((c, desc)) = &p.ordenar {
        let dir = if *desc { "de mayor a menor" } else { "de menor a mayor" };
        match c {
            Some(c) => s.push_str(&format!(", ordenado por {} {dir}", campo(c))),
            None if p.accion == Accion::Ver => s.push_str(&format!(", {dir}")),
            None => s.push_str(&format!(", ordenado por el resultado {dir}")),
        }
    }
    if let Some(n) = p.limite {
        s.push_str(&format!(", solo los {n} primeros"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogo::ejemplo_completo::tienda;
    use crate::constructor::generar_sql;

    fn sql(frase: &str) -> String {
        let cat = tienda();
        let i = interpretar(&cat, frase).unwrap_or_else(|e| panic!("{frase}: {e}"));
        let m = a_modelo(&cat, &i.peticion).unwrap_or_else(|e| panic!("{frase}: {e}"));
        generar_sql(&m, cat.dialecto).unwrap()
    }

    fn interp(frase: &str) -> Interpretacion {
        interpretar(&tienda(), frase).unwrap_or_else(|e| panic!("{frase}: {e}"))
    }

    fn campo(t: &str, c: &str) -> CampoGuiado {
        CampoGuiado { tabla: RefTabla::new(None, t), columna: c.into() }
    }

    #[test]
    fn ejemplo_del_diseno() {
        let i = interp("cuántos pedidos por país del cliente con total mayor que 100 de mayor a menor, los 10 primeros");
        let p = &i.peticion;
        assert_eq!(p.accion, Accion::Contar);
        assert_eq!(p.de.nombre, "pedidos");
        assert_eq!(p.agrupar_por, vec![campo("clientes", "pais")]);
        assert_eq!(p.donde, vec![CondicionGuiada { campo: campo("pedidos", "total"), operador: Operador::Mayor, valores: vec!["100".into()] }]);
        assert_eq!(p.ordenar, Some((None, true)));
        assert_eq!(p.limite, Some(10));
        assert!(i.ignorado.is_empty(), "{:?}", i.ignorado);
        assert!(i.confianza >= 80, "{}", i.confianza);
        assert!(i.entendido.starts_with("Contar pedidos por pais de clientes, donde total es mayor que 100"), "{}", i.entendido);
        let s = sql("cuántos pedidos por país del cliente con total mayor que 100 de mayor a menor, los 10 primeros");
        assert_eq!(
            s,
            "SELECT c.pais, COUNT(*) AS cantidad\nFROM pedidos p\n  LEFT JOIN clientes c ON p.cliente_id = c.id\n\
             WHERE p.total > 100\nGROUP BY c.pais\nORDER BY COUNT(*) DESC\nLIMIT 10"
        );
    }

    #[test]
    fn verbos_y_campos() {
        let p = interp("ver nombre y email de los clientes").peticion;
        assert_eq!((p.accion, p.de.nombre.as_str()), (Accion::Ver, "clientes"));
        assert_eq!(p.campos, vec![campo("clientes", "nombre"), campo("clientes", "email")]);
        assert_eq!(sql("ver nombre y email de los clientes"), "SELECT nombre, email\nFROM clientes");
        let p = interp("suma del total de pedidos").peticion;
        assert_eq!((p.accion, p.campos.clone()), (Accion::Sumar, vec![campo("pedidos", "total")]));
        assert_eq!(sql("suma del total de pedidos"), "SELECT SUM(total) AS suma_total\nFROM pedidos");
        let p = interp("media de precio de productos por categoría").peticion;
        assert_eq!(p.accion, Accion::Media);
        assert_eq!(p.campos, vec![campo("productos", "precio")]);
        assert_eq!(p.agrupar_por, vec![campo("categorias", "nombre")]);
        assert_eq!(
            sql("media de precio de productos por categoría"),
            "SELECT c.nombre, AVG(p.precio) AS media_precio\nFROM productos p\n  LEFT JOIN categorias c ON p.categoria_id = c.id\nGROUP BY c.nombre"
        );
        let p = interp("máximo precio de productos").peticion;
        assert_eq!((p.accion, p.campos.clone()), (Accion::Maximo, vec![campo("productos", "precio")]));
        let p = interp("cuántos países distintos de clientes").peticion;
        assert_eq!((p.accion, p.campos.clone()), (Accion::ContarDistintos, vec![campo("clientes", "pais")]));
        assert_eq!(sql("cuántos países distintos de clientes"), "SELECT COUNT(DISTINCT pais) AS distintos_pais\nFROM clientes");
        // Sin verbo: ver; «total de pedidos» sin campo: contar.
        assert_eq!(interp("clientes").peticion.accion, Accion::Ver);
        assert!(interp("clientes").confianza < interp("ver clientes").confianza);
        assert_eq!(interp("total de pedidos").peticion.accion, Accion::Contar);
        // Por comentario: «correo electrónico».
        assert_eq!(interp("ver correo electrónico de clientes").peticion.campos, vec![campo("clientes", "email")]);
        // Singular, mayúsculas y tildes.
        assert_eq!(interp("MUESTRA EL CLIENTE").peticion.de.nombre, "clientes");
        assert_eq!(interp("listar lineas de pedido").peticion.de.nombre, "lineas_pedido");
    }

    #[test]
    fn condiciones() {
        let c = |f: &str| interp(f).peticion.donde;
        assert_eq!(c("clientes cuyo país es España")[0], CondicionGuiada { campo: campo("clientes", "pais"), operador: Operador::Igual, valores: vec!["España".into()] });
        assert_eq!(c("clientes con nombre que empieza por 'Mar'")[0].operador, Operador::EmpiezaPor);
        assert_eq!(c("clientes con nombre que empieza por 'Mar'")[0].valores, vec!["Mar"]);
        assert_eq!(c("productos con precio entre 10 y 20")[0], CondicionGuiada { campo: campo("productos", "precio"), operador: Operador::Entre, valores: vec!["10".into(), "20".into()] });
        let v = c("clientes donde país es uno de España, Francia y Portugal y nombre contiene ana");
        assert_eq!(v.len(), 2, "{v:?}");
        assert_eq!(v[0].operador, Operador::En);
        assert_eq!(v[0].valores, vec!["España", "Francia", "Portugal"]);
        assert_eq!((v[1].operador, v[1].valores.clone()), (Operador::Contiene, vec!["ana".to_string()]));
        assert_eq!(c("clientes con email vacío")[0].operador, Operador::EsNulo);
        assert_eq!(c("clientes sin email")[0], CondicionGuiada { campo: campo("clientes", "email"), operador: Operador::EsNulo, valores: vec![] });
        assert_eq!(c("clientes cuyo email no está vacío")[0].operador, Operador::NoEsNulo);
        assert_eq!(c("pedidos con total al menos 50 y estado distinto de 'anulado'").len(), 2);
        assert_eq!(c("clientes cuyo país es España o Francia")[0].valores.len(), 2);
        assert_eq!(c("pedidos con total >= 100")[0].operador, Operador::MayorIgual);
        assert_eq!(c("pedidos con total mayor que 100 euros")[0].valores, vec!["100"]);
        // Campo de otra tabla.
        let v = c("pedidos donde el país del cliente es 'ES'");
        assert_eq!(v[0].campo, campo("clientes", "pais"));
    }

    #[test]
    fn fechas_relativas() {
        let p = interp("pedidos de este mes").peticion;
        assert_eq!(p.donde, vec![CondicionGuiada { campo: campo("pedidos", "fecha"), operador: Operador::Igual, valores: vec!["este mes".into()] }]);
        let s = sql("pedidos de este mes");
        assert!(s.contains("WHERE fecha >= date('now', 'start of month')\n  AND fecha < date('now', 'start of month', '+1 month')"), "{s}");
        let s = sql("cuántos pedidos en los últimos 7 días");
        assert!(s.contains("fecha >= date('now', '-7 day')") && s.contains("fecha < date('now', '+1 day')"), "{s}");
        let s = sql("clientes con fecha de alta de hoy");
        assert!(s.contains("fecha_alta >= date('now')"), "{s}");
        // Por dialecto.
        let mut cat = tienda();
        let pet = interp("pedidos de esta semana").peticion;
        for (d, trozo) in [
            (Dialecto::Postgres, "CAST(date_trunc('week', CURRENT_DATE) AS date) + 7"),
            (Dialecto::MySql, "CURDATE() - INTERVAL WEEKDAY(CURDATE()) DAY + INTERVAL 7 DAY"),
            (Dialecto::SqlServer, "DATEADD(day, 7, DATEADD(day, -((DATEPART(weekday, GETDATE()) + @@DATEFIRST - 2) % 7), CAST(GETDATE() AS date)))"),
        ] {
            cat.dialecto = d;
            let s = generar_sql(&a_modelo(&cat, &pet).unwrap(), d).unwrap();
            assert!(s.contains(trozo), "{d}: {s}");
            assert!(sqlparser::parser::Parser::parse_sql(d.analizador().as_ref(), &s).is_ok(), "{d}: {s}");
        }
    }

    #[test]
    fn orden_y_limite() {
        let p = interp("ver clientes ordenados por nombre, los 5 primeros").peticion;
        assert_eq!(p.ordenar, Some((Some(campo("clientes", "nombre")), false)));
        assert_eq!(p.limite, Some(5));
        let p = interp("muestra los pedidos más recientes, primeros diez").peticion;
        assert_eq!(p.ordenar, Some((Some(campo("pedidos", "fecha")), true)));
        assert_eq!(p.limite, Some(10));
        let p = interp("los 3 últimos pedidos").peticion;
        assert_eq!((p.limite, p.ordenar.clone()), (Some(3), Some((Some(campo("pedidos", "fecha")), true))));
        let s = sql("ver productos ordenado por precio de mayor a menor top 3");
        assert_eq!(s, "SELECT *\nFROM productos\nORDER BY precio DESC\nLIMIT 3");
    }

    #[test]
    fn caminos_de_claves_foraneas() {
        let cat = tienda();
        // De líneas a categorías: líneas → productos → categorías.
        let pet = PeticionGuiada {
            accion: Accion::Sumar,
            de: RefTabla::new(None, "lineas_pedido"),
            campos: vec![campo("lineas_pedido", "cantidad")],
            donde: vec![],
            agrupar_por: vec![campo("categorias", "nombre")],
            ordenar: Some((None, true)),
            limite: None,
        };
        let m = a_modelo(&cat, &pet).unwrap();
        assert_eq!(m.tablas.len(), 3);
        assert_eq!(m.uniones.len(), 2);
        let s = generar_sql(&m, Dialecto::Sqlite).unwrap();
        assert_eq!(
            s,
            "SELECT c.nombre, SUM(lp.cantidad) AS suma_cantidad\nFROM lineas_pedido lp\n  JOIN productos p ON lp.producto_id = p.id\n\
             \x20 LEFT JOIN categorias c ON p.categoria_id = c.id\nGROUP BY c.nombre\nORDER BY SUM(lp.cantidad) DESC"
        );
        // De madre a hija: clientes → pedidos.
        let pet = PeticionGuiada {
            accion: Accion::Ver,
            de: RefTabla::new(None, "clientes"),
            campos: vec![campo("clientes", "nombre")],
            donde: vec![CondicionGuiada { campo: campo("pedidos", "total"), operador: Operador::Mayor, valores: vec!["1000".into()] }],
            agrupar_por: vec![],
            ordenar: None,
            limite: None,
        };
        let s = generar_sql(&a_modelo(&cat, &pet).unwrap(), Dialecto::Sqlite).unwrap();
        assert!(s.contains("FROM clientes c\n  JOIN pedidos p ON c.id = p.cliente_id\nWHERE p.total > 1000"), "{s}");
        // Errores claros.
        let mut mal = pet.clone();
        mal.campos = vec![campo("clientes", "nombr")];
        match a_modelo(&cat, &mal) {
            Err(Error::Invalido(m)) => assert!(m.contains("¿«nombre»?"), "{m}"),
            otro => panic!("{otro:?}"),
        }
        let mut sin_campo = pet.clone();
        sin_campo.accion = Accion::Sumar;
        sin_campo.campos.clear();
        assert!(matches!(a_modelo(&cat, &sin_campo), Err(Error::Invalido(_))));
    }

    #[test]
    fn valores_segun_tipo() {
        let cat = tienda();
        let pet = |c: &str, v: &str| PeticionGuiada {
            accion: Accion::Ver,
            de: RefTabla::new(None, "clientes"),
            campos: vec![],
            donde: vec![CondicionGuiada { campo: campo("clientes", c), operador: Operador::Igual, valores: vec![v.into()] }],
            agrupar_por: vec![],
            ordenar: None,
            limite: None,
        };
        let s = |c: &str, v: &str, d: Dialecto| generar_sql(&a_modelo(&cat, &pet(c, v)).unwrap(), d).unwrap();
        assert!(s("activo", "sí", Dialecto::Postgres).contains("activo = TRUE"));
        assert!(s("activo", "no", Dialecto::Sqlite).contains("activo = 0"));
        assert!(s("fecha_alta", "31/01/2026", Dialecto::Postgres).contains("fecha_alta = '2026-01-31'"));
        assert!(s("fecha_alta", "31/01/2026", Dialecto::SqlServer).contains("fecha_alta = '20260131'"));
        assert!(s("id", "12,5", Dialecto::Postgres).contains("id = 12.5"));
        assert!(s("nombre", "007", Dialecto::Postgres).contains("nombre = '007'"));
    }

    /// Peticiones al azar sobre la tienda: el SQL que sale lo entiende el
    /// analizador de cada dialecto y la validación no encuentra errores ni
    /// peligros en él.
    #[test]
    fn propiedad_peticiones_validas_en_todos_los_dialectos() {
        use crate::lexico::pruebas::Azar;
        use crate::validacion::{OpcionesValidacion, Severidad, validar};
        let base = tienda();
        let mut az = Azar::new(99);
        let acciones = [Accion::Ver, Accion::Contar, Accion::ContarDistintos, Accion::Sumar, Accion::Media, Accion::Maximo, Accion::Minimo];
        let ops = [
            (Operador::Igual, vec!["5"]),
            (Operador::Distinto, vec!["x"]),
            (Operador::Mayor, vec!["10"]),
            (Operador::MenorIgual, vec!["2026-01-31"]),
            (Operador::Contiene, vec!["a_b%"]),
            (Operador::EmpiezaPor, vec!["O'B"]),
            (Operador::En, vec!["1", "2", "tres"]),
            (Operador::NoEn, vec!["x"]),
            (Operador::Entre, vec!["1", "9"]),
            (Operador::EsNulo, vec![]),
            (Operador::NoEsNulo, vec![]),
            (Operador::Igual, vec!["hoy"]),
            (Operador::Igual, vec!["este mes"]),
            (Operador::Mayor, vec!["últimos 7 días"]),
        ];
        let campos: Vec<CampoGuiado> =
            base.tablas.iter().flat_map(|t| t.columnas.iter().map(|c| campo(&t.tabla.nombre, &c.nombre))).collect();
        let numericos: Vec<CampoGuiado> = campos.iter().filter(|c| ["total", "precio", "cantidad"].contains(&c.columna.as_str())).cloned().collect();
        for d in Dialecto::TODOS {
            let mut cat = base.clone();
            cat.dialecto = d;
            for i in 0..150 {
                let accion = az.elegir(&acciones);
                let de = az.elegir(&base.tablas).tabla.clone();
                let campos_p = match accion {
                    Accion::Ver => (0..az.hasta(3)).map(|_| az.elegir(&campos)).collect(),
                    Accion::Contar => vec![],
                    _ => vec![az.elegir(&numericos)],
                };
                let donde = (0..az.hasta(3))
                    .map(|_| {
                        let (operador, v) = az.elegir(&ops);
                        let campo = if v.first().is_some_and(|x| x.contains("hoy") || x.contains("mes") || x.contains("días")) {
                            campo("pedidos", "fecha")
                        } else {
                            az.elegir(&campos)
                        };
                        CondicionGuiada { campo, operador, valores: v.iter().map(|s| s.to_string()).collect() }
                    })
                    .collect();
                let agrupar_por = if accion != Accion::Ver && az.moneda() { vec![az.elegir(&campos)] } else { vec![] };
                let pet = PeticionGuiada {
                    accion,
                    de,
                    campos: campos_p,
                    donde,
                    agrupar_por,
                    ordenar: if az.moneda() { Some((None, az.moneda())) } else { None },
                    limite: if az.moneda() { Some(1 + az.hasta(50) as u64) } else { None },
                };
                let m = match a_modelo(&cat, &pet) {
                    Ok(m) => m,
                    Err(Error::Invalido(_)) => continue,
                    Err(e) => panic!("{d} #{i}: {e}"),
                };
                let s = generar_sql(&m, d).unwrap_or_else(|e| panic!("{d} #{i}: {e}\n{pet:?}"));
                assert!(sqlparser::parser::Parser::parse_sql(d.analizador().as_ref(), &s).is_ok(), "{d} #{i}:\n{s}");
                let graves: Vec<_> = validar(&cat, &s, &OpcionesValidacion::default())
                    .into_iter()
                    .filter(|x| x.severidad >= Severidad::Error)
                    .collect();
                assert!(graves.is_empty(), "{d} #{i}:\n{s}\n{graves:#?}");
            }
        }
    }

    #[test]
    fn frases_no_entendidas() {
        let cat = tienda();
        assert!(matches!(interpretar(&cat, ""), Err(Error::FraseNoEntendida(_))));
        assert!(matches!(interpretar(&cat, "ver facturas del mes"), Err(Error::FraseNoEntendida(_))));
        let i = interpretar(&cat, "ver clientes con color azul").unwrap();
        assert!(!i.ignorado.is_empty());
        assert!(i.confianza < 70, "{}", i.confianza);
        // Ninguna frase hace fallar al intérprete.
        for f in ["???", "de de de", "ver , , y", "cuántos", "clientes donde", "pedidos entre", "'sin cerrar", "pedidos por"] {
            let _ = interpretar(&cat, f);
        }
        use crate::lexico::pruebas::Azar;
        let palabras = [
            "ver", "cuántos", "suma", "media", "de", "del", "los", "pedidos", "clientes", "productos", "por", "país",
            "total", "con", "donde", "mayor", "que", "menor", "entre", "y", "o", "es", "uno", "contiene", "'x'", "100",
            "hoy", "este", "mes", "últimos", "7", "días", "ordenado", "de mayor a menor", "los 5 primeros", ",", "sin",
            "email", "vacío", "«", "\"", "precio", "categoría",
        ];
        let mut az = Azar::new(23);
        for _ in 0..1500 {
            let n = 1 + az.hasta(12);
            let frase: Vec<&str> = (0..n).map(|_| az.elegir(&palabras)).collect();
            let frase = frase.join(" ");
            if let Ok(i) = interpretar(&cat, &frase) {
                assert!(i.confianza <= 100);
                // Lo entendido siempre se puede construir o da un error claro.
                match a_modelo(&cat, &i.peticion) {
                    Ok(m) => {
                        let s = generar_sql(&m, cat.dialecto).unwrap_or_else(|e| panic!("{frase}: {e}"));
                        assert!(sqlparser::parser::Parser::parse_sql(cat.dialecto.analizador().as_ref(), &s).is_ok(), "{frase}:\n{s}");
                    }
                    Err(Error::Invalido(_)) => {}
                    Err(e) => panic!("{frase}: {e}"),
                }
            }
        }
    }
}
