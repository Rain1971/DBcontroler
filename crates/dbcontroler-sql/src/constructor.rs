//! Modelo del constructor visual de consultas.
//!
//! La interfaz muestra las tablas como tarjetas en un lienzo, las uniones
//! como líneas entre columnas y, debajo, una rejilla de columnas de salida
//! (alias, agregado, orden, filtro). Todo eso es un [`ModeloConsulta`]: la
//! interfaz solo lo pinta y lo modifica; el SQL sale de [`generar_sql`] y
//! al revés con [`desde_sql`].
//!
//! Una caja del lienzo puede ser también una subconsulta: un
//! [`ModeloConsulta`] completo dentro de un [`NodoTabla`]
//! ([`NodoTabla::subconsulta`]), que fuera se ve como una tabla más con sus
//! columnas de salida ([`columnas_nodo`]) y se une con las demás igual. Las
//! subconsultas pueden contener otras (cajas de cajas). Las operaciones de
//! agrupar varias cajas en una subconsulta, deshacerla y el análisis de
//! índices están en el submódulo `cajas`.
//!
//! Lo que el modelo no puede representar (UNION, CTE, subconsultas
//! correlacionadas, funciones de ventana…) hace que [`desde_sql`] devuelva
//! [`crate::Error::NoRepresentable`]; la interfaz lo dice y deja el SQL en el
//! editor.

mod cajas;
pub use cajas::*;

use serde::{Deserialize, Serialize};

use sqlparser::ast::{
    BinaryOperator, Distinct, DuplicateTreatment, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr,
    Join, JoinConstraint, JoinOperator, LimitClause, ObjectName, OrderByKind, OrderBySort, Query, SelectItem,
    SelectItemQualifiedWildcardKind, SetExpr, Statement, TableFactor, TopQuantity, UnaryOperator, Value,
};
use sqlparser::parser::Parser;

use crate::catalogo::TablaCat;
use crate::completado::alias_para;
use crate::dialecto::FormaLimite;
use crate::formato::en_una_linea;
use crate::{Catalogo, Dialecto, Error, Posicion, RefTabla, Result};

/// Identificador de una tabla dentro del modelo (estable al reordenar).
pub type IdNodo = u32;

/// Tabla colocada en el lienzo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodoTabla {
    pub id: IdNodo,
    pub tabla: RefTabla,
    pub alias: String,
    /// Posición de la tarjeta en el lienzo (píxeles lógicos).
    pub x: f32,
    pub y: f32,
    /// Tarjeta plegada (solo el título).
    #[serde(default)]
    pub plegada: bool,
    /// Si la caja es una subconsulta (tabla derivada), su modelo. Entonces
    /// `tabla` solo lleva el nombre que se muestra (el alias) y no se busca
    /// en el catálogo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subconsulta: Option<Box<ModeloConsulta>>,
}

impl NodoTabla {
    /// ¿Es una subconsulta?
    pub fn es_subconsulta(&self) -> bool {
        self.subconsulta.is_some()
    }
}

/// Columna de una tabla del modelo.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RefColumna {
    pub nodo: IdNodo,
    pub columna: String,
}

/// Tipo de unión.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TipoUnion {
    /// Solo las filas con pareja en las dos tablas.
    #[default]
    Interna,
    /// Todas las de la izquierda.
    Izquierda,
    /// Todas las de la derecha (no existe en SQLite antiguo: se invierte).
    Derecha,
    /// Todas las de las dos (MySQL y MariaDB no la tienen: se emula con
    /// UNION de izquierda y derecha y el modelo lo marca como no editable).
    Completa,
    Cruzada,
}

/// Unión entre dos tablas por una o varias parejas de columnas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Union {
    pub tipo: TipoUnion,
    pub izquierda: IdNodo,
    pub derecha: IdNodo,
    /// Parejas (izquierda, derecha) unidas con `=` y `AND`.
    pub parejas: Vec<(String, String)>,
    /// Se creó automáticamente a partir de una clave foránea.
    #[serde(default)]
    pub de_foranea: bool,
}

/// Función de agregado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Agregado {
    Contar,
    ContarDistintos,
    Sumar,
    Media,
    Minimo,
    Maximo,
}

/// Expresión de una columna de salida o de un filtro.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Expresion {
    Columna(RefColumna),
    /// `*` de todas las tablas o de una.
    Todas(Option<IdNodo>),
    /// Expresión libre escrita por el usuario (se copia tal cual).
    Libre(String),
}

/// Columna de salida (una fila de la rejilla inferior).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnaSalida {
    pub expresion: Expresion,
    pub agregado: Option<Agregado>,
    pub alias: Option<String>,
    /// Se puede ocultar sin borrarla (sigue sirviendo para ordenar).
    pub visible: bool,
}

/// Operador de comparación de un filtro.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Operador {
    Igual,
    Distinto,
    Menor,
    MenorIgual,
    Mayor,
    MayorIgual,
    /// Contiene (`LIKE '%v%'`, escapando comodines).
    Contiene,
    EmpiezaPor,
    TerminaEn,
    /// `LIKE` con el patrón tal cual.
    Como,
    En,
    NoEn,
    Entre,
    EsNulo,
    NoEsNulo,
}

/// Valor de un filtro. Los literales se escriben con
/// [`Dialecto::literal_texto`] o como números; los parámetros generan
/// marcadores que la interfaz pide al ejecutar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ValorFiltro {
    Ninguno,
    Texto(String),
    Numero(String),
    Booleano(bool),
    Lista(Vec<String>),
    Rango(String, String),
    Columna(RefColumna),
    Parametro(String),
    Libre(String),
}

/// Condición simple.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Condicion {
    pub izquierda: Expresion,
    /// Se aplica a un agregado (va a HAVING).
    pub agregado: Option<Agregado>,
    pub operador: Operador,
    pub valor: ValorFiltro,
    /// Desactivada temporalmente (se conserva pero no se genera).
    #[serde(default)]
    pub desactivada: bool,
}

/// Conector de un grupo de condiciones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Conector {
    #[default]
    Y,
    O,
}

/// Árbol de condiciones.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct GrupoCondiciones {
    pub conector: Conector,
    pub negado: bool,
    pub elementos: Vec<ElementoFiltro>,
}

/// Elemento de un grupo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ElementoFiltro {
    Condicion(Condicion),
    Grupo(GrupoCondiciones),
}

/// Criterio de orden.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Orden {
    pub expresion: Expresion,
    pub agregado: Option<Agregado>,
    pub descendente: bool,
    /// `NULLS FIRST/LAST` donde exista; `None` = lo del servidor.
    pub nulos_primero: Option<bool>,
}

/// Modelo completo de una consulta SELECT.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ModeloConsulta {
    pub tablas: Vec<NodoTabla>,
    pub uniones: Vec<Union>,
    /// Vacío = `SELECT *`.
    pub columnas: Vec<ColumnaSalida>,
    pub distintas: bool,
    /// Filtros de filas (WHERE).
    pub filtro: GrupoCondiciones,
    /// Columnas por las que se agrupa. Si está vacío pero hay agregados, se
    /// agrupa automáticamente por las columnas no agregadas
    /// ([`ModeloConsulta::agrupacion_automatica`]).
    pub agrupar: Vec<Expresion>,
    /// Filtros de grupos (HAVING).
    pub filtro_grupos: GrupoCondiciones,
    pub orden: Vec<Orden>,
    pub limite: Option<u64>,
    pub desplazamiento: Option<u64>,
    /// Agrupar solo por las columnas no agregadas (lo normal).
    #[serde(default = "verdadero")]
    pub agrupacion_automatica: bool,
}

fn verdadero() -> bool {
    true
}

impl ModeloConsulta {
    /// Añade una tabla con un alias libre y la une automáticamente con las
    /// que ya hay si existe una clave foránea entre ellas. Devuelve su id.
    pub fn anadir_tabla(&mut self, catalogo: &Catalogo, tabla: RefTabla, x: f32, y: f32) -> IdNodo {
        let id = self.id_libre();
        let existentes: Vec<String> = self.tablas.iter().map(|n| n.alias.clone()).collect();
        let alias = alias_para(&tabla.nombre, &existentes);
        self.tablas.push(NodoTabla { id, tabla, alias, x, y, plegada: false, subconsulta: None });
        if let Some(u) = sugerir_uniones(catalogo, self, id).into_iter().next() {
            self.uniones.push(u);
        }
        id
    }

    /// Une a mano dos columnas de cajas distintas (`a = b`). Si ya hay una
    /// unión entre esas cajas se le añade la pareja (una cruzada pasa a
    /// interna); si no, se crea una interna con `a` a la izquierda. Devuelve
    /// la posición de la unión.
    pub fn unir_columnas(&mut self, a: &RefColumna, b: &RefColumna) -> Result<usize> {
        if a.nodo == b.nodo {
            return Err(Error::Invalido("Las dos columnas son de la misma caja: arrastre sobre una columna de otra tabla".into()));
        }
        if self.nodo(a.nodo).is_none() || self.nodo(b.nodo).is_none() {
            return Err(Error::Invalido("Esa caja ya no está en la consulta".into()));
        }
        if let Some(i) = self.uniones.iter().position(|u| (u.izquierda, u.derecha) == (a.nodo, b.nodo) || (u.izquierda, u.derecha) == (b.nodo, a.nodo)) {
            let u = &mut self.uniones[i];
            let pareja = if u.izquierda == a.nodo { (a.columna.clone(), b.columna.clone()) } else { (b.columna.clone(), a.columna.clone()) };
            if !u.parejas.iter().any(|p| p.0.eq_ignore_ascii_case(&pareja.0) && p.1.eq_ignore_ascii_case(&pareja.1)) {
                u.parejas.push(pareja);
                u.de_foranea = false;
            }
            if u.tipo == TipoUnion::Cruzada {
                u.tipo = TipoUnion::Interna;
            }
            return Ok(i);
        }
        self.uniones.push(Union {
            tipo: TipoUnion::Interna,
            izquierda: a.nodo,
            derecha: b.nodo,
            parejas: vec![(a.columna.clone(), b.columna.clone())],
            de_foranea: false,
        });
        Ok(self.uniones.len() - 1)
    }

    /// Quita una tabla y todo lo que la menciona (uniones, columnas,
    /// filtros, orden).
    pub fn quitar_tabla(&mut self, id: IdNodo) {
        self.tablas.retain(|n| n.id != id);
        self.uniones.retain(|u| u.izquierda != id && u.derecha != id);
        self.columnas.retain(|c| !menciona(&c.expresion, id));
        self.agrupar.retain(|e| !menciona(e, id));
        self.orden.retain(|o| !menciona(&o.expresion, id));
        quitar_de_grupo(&mut self.filtro, id);
        quitar_de_grupo(&mut self.filtro_grupos, id);
    }

    /// Nodo por id.
    pub fn nodo(&self, id: IdNodo) -> Option<&NodoTabla> {
        self.tablas.iter().find(|n| n.id == id)
    }

    /// Siguiente id libre.
    pub fn id_libre(&self) -> IdNodo {
        self.tablas.iter().map(|n| n.id + 1).max().unwrap_or(1)
    }

    /// Comprueba la coherencia (tablas sin unir, alias repetidos,
    /// agregados sin agrupación posible…). Devuelve mensajes en español.
    pub fn problemas(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.tablas.is_empty() {
            v.push("Añada al menos una tabla.".to_string());
            return v;
        }
        let mut vistos: Vec<String> = Vec::new();
        for n in &self.tablas {
            if vistos.iter().any(|a| a.eq_ignore_ascii_case(&n.alias)) {
                v.push(format!("El alias «{}» está repetido: cada tabla necesita uno distinto.", n.alias));
            }
            vistos.push(n.alias.clone());
        }
        for u in &self.uniones {
            match (self.nodo(u.izquierda), self.nodo(u.derecha)) {
                (Some(a), Some(b)) => {
                    if u.parejas.is_empty() && u.tipo != TipoUnion::Cruzada {
                        v.push(format!("La unión entre {} y {} no tiene columnas.", a.alias, b.alias));
                    }
                }
                _ => v.push("Hay una unión con una tabla que ya no está.".to_string()),
            }
        }
        // Tablas sueltas.
        if self.tablas.len() > 1 {
            let mut grupo: Vec<IdNodo> = self.tablas.iter().map(|n| n.id).collect();
            let primero = grupo[0];
            let mut unidas = vec![primero];
            let mut cambio = true;
            while cambio {
                cambio = false;
                for u in &self.uniones {
                    let (a, b) = (unidas.contains(&u.izquierda), unidas.contains(&u.derecha));
                    if a != b {
                        unidas.push(if a { u.derecha } else { u.izquierda });
                        cambio = true;
                    }
                }
            }
            grupo.retain(|id| !unidas.contains(id));
            for id in grupo {
                if let Some(n) = self.nodo(id) {
                    v.push(format!("La tabla {} no está unida a las demás: saldrá un producto cartesiano (arrastre una columna sobre otra para unirlas).", n.alias));
                }
            }
        }
        let falta_nodo = |e: &Expresion| match e {
            Expresion::Columna(rc) => self.nodo(rc.nodo).is_none(),
            Expresion::Todas(Some(id)) => self.nodo(*id).is_none(),
            _ => false,
        };
        if self.columnas.iter().any(|c| falta_nodo(&c.expresion)) || self.orden.iter().any(|o| falta_nodo(&o.expresion)) {
            v.push("Una columna usa una tabla que ya no está en la consulta.".to_string());
        }
        for c in &self.columnas {
            if let (Expresion::Todas(_), Some(a)) = (&c.expresion, c.agregado)
                && !matches!(a, Agregado::Contar)
            {
                v.push("Solo se puede contar «*»; para sumar o promediar elija una columna.".to_string());
            }
        }
        let hay_agregados = self.columnas.iter().any(|c| c.agregado.is_some());
        if hay_agregados
            && self.agrupacion_automatica
            && self.agrupar.is_empty()
            && self.columnas.iter().any(|c| c.visible && c.agregado.is_none() && matches!(c.expresion, Expresion::Todas(_)))
        {
            v.push("No se puede agrupar por «*»: elija las columnas por las que agrupar.".to_string());
        }
        if grupo_tiene_agregados(&self.filtro) {
            v.push("Las condiciones sobre agregados (COUNT, SUM…) van en el filtro de grupos (HAVING).".to_string());
        }
        for n in &self.tablas {
            let Some(s) = &n.subconsulta else { continue };
            for p in s.problemas() {
                v.push(format!("En la subconsulta {}: {p}", n.alias));
            }
            for c in s.columnas.iter().filter(|c| c.visible) {
                if nombre_salida(c).is_none() && !matches!(c.expresion, Expresion::Todas(_)) {
                    v.push(format!(
                        "En la subconsulta {}: la columna «{}» necesita un alias para poder usarla fuera.",
                        n.alias,
                        match &c.expresion {
                            Expresion::Libre(t) => t.trim().to_string(),
                            _ => String::new(),
                        }
                    ));
                }
            }
            let mut nombres: Vec<String> = Vec::new();
            for x in nombres_salida(s) {
                if let Some(x) = x {
                    if nombres.iter().any(|y| y.eq_ignore_ascii_case(&x)) {
                        v.push(format!("En la subconsulta {}: la columna «{x}» sale dos veces; póngale otro alias.", n.alias));
                    }
                    nombres.push(x);
                }
            }
        }
        v
    }

    /// Nodo por id, para cambiarlo.
    pub fn nodo_mut(&mut self, id: IdNodo) -> Option<&mut NodoTabla> {
        self.tablas.iter_mut().find(|n| n.id == id)
    }

    /// Modelo al que lleva una ruta de cajas (`[]` = este; `[3, 1]` = la
    /// subconsulta 1 dentro de la subconsulta 3).
    pub fn en_ruta(&self, ruta: &[IdNodo]) -> Option<&ModeloConsulta> {
        let mut m = self;
        for id in ruta {
            m = m.nodo(*id)?.subconsulta.as_deref()?;
        }
        Some(m)
    }

    /// Como [`ModeloConsulta::en_ruta`], para cambiarlo.
    pub fn en_ruta_mut(&mut self, ruta: &[IdNodo]) -> Option<&mut ModeloConsulta> {
        let mut m = self;
        for id in ruta {
            m = m.nodo_mut(*id)?.subconsulta.as_deref_mut()?;
        }
        Some(m)
    }
}

/// Nombre con el que sale una columna de una subconsulta: su alias, el
/// nombre de la columna o, para un agregado sin alias, uno automático
/// (`suma_total`, `cuenta`…) que el generador escribe con `AS`. `None` para
/// `*` y para expresiones libres sin alias.
pub fn nombre_salida(c: &ColumnaSalida) -> Option<String> {
    if let Some(a) = c.alias.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        return Some(a.to_string());
    }
    let col = match &c.expresion {
        Expresion::Columna(rc) => Some(rc.columna.as_str()),
        Expresion::Todas(_) => None,
        Expresion::Libre(_) => return None,
    };
    match (c.agregado, col) {
        (None, Some(x)) => Some(x.to_string()),
        (None, None) => None,
        (Some(a), x) => {
            let prefijo = match a {
                Agregado::Contar => "cuenta",
                Agregado::ContarDistintos => "distintos",
                Agregado::Sumar => "suma",
                Agregado::Media => "media",
                Agregado::Minimo => "minimo",
                Agregado::Maximo => "maximo",
            };
            Some(match x {
                Some(x) => format!("{prefijo}_{x}"),
                None => prefijo.to_string(),
            })
        }
    }
}

/// Nombres de salida de todas las columnas del modelo (en su orden;
/// `None` para `*`, expresiones libres sin alias y columnas ocultas). Los
/// alias automáticos de agregados que chocarían con otro nombre llevan
/// `_2`, `_3`… El generador y [`columnas_salida`] usan esta misma lista.
pub fn nombres_salida(m: &ModeloConsulta) -> Vec<Option<String>> {
    let automatico = |c: &ColumnaSalida| c.alias.as_deref().is_none_or(|a| a.trim().is_empty()) && c.agregado.is_some();
    let mut usados: Vec<String> = m
        .columnas
        .iter()
        .filter(|c| c.visible && !automatico(c))
        .filter_map(nombre_salida)
        .collect();
    m.columnas
        .iter()
        .map(|c| {
            if !c.visible {
                return None;
            }
            let base = nombre_salida(c)?;
            if !automatico(c) {
                return Some(base);
            }
            let mut nombre = base.clone();
            let mut k = 2;
            while usados.iter().any(|u| u.eq_ignore_ascii_case(&nombre)) {
                nombre = format!("{base}_{k}");
                k += 1;
            }
            usados.push(nombre.clone());
            Some(nombre)
        })
        .collect()
}

/// Columna tal como se ve desde fuera de una caja.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnaNodo {
    pub nombre: String,
    pub tipo: String,
    pub nulable: bool,
    pub en_clave_primaria: bool,
    /// Tabla y columna reales de las que sale tal cual (sin agregar ni
    /// calcular). Sirve para las claves foráneas y los índices de las
    /// subconsultas.
    pub origen: Option<(RefTabla, String)>,
}

/// Columnas de una caja: las de la tabla según el catálogo o las de salida
/// de la subconsulta.
pub fn columnas_nodo(cat: &Catalogo, n: &NodoTabla) -> Vec<ColumnaNodo> {
    match &n.subconsulta {
        Some(s) => columnas_salida(cat, s),
        None => cat
            .tabla(n.tabla.esquema.as_deref(), &n.tabla.nombre)
            .map(|t| {
                t.columnas
                    .iter()
                    .map(|c| ColumnaNodo {
                        nombre: c.nombre.clone(),
                        tipo: c.tipo.clone(),
                        nulable: c.nulable,
                        en_clave_primaria: c.en_clave_primaria,
                        origen: Some((t.tabla.clone(), c.nombre.clone())),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// Columnas que devuelve un modelo (lo que se ve de una subconsulta desde
/// fuera). `*` se expande con las columnas de las cajas; las expresiones
/// libres sin alias no salen (no tienen un nombre fiable).
pub fn columnas_salida(cat: &Catalogo, m: &ModeloConsulta) -> Vec<ColumnaNodo> {
    let todas_de = |id: Option<IdNodo>| -> Vec<ColumnaNodo> {
        m.tablas
            .iter()
            .filter(|n| id.is_none_or(|i| n.id == i))
            .flat_map(|n| columnas_nodo(cat, n))
            .map(|mut c| {
                c.en_clave_primaria = false;
                c
            })
            .collect()
    };
    if m.columnas.is_empty() {
        return todas_de(None);
    }
    let mut v = Vec::new();
    for (c, nombre) in m.columnas.iter().zip(nombres_salida(m)).filter(|(c, _)| c.visible) {
        if let (Expresion::Todas(id), None) = (&c.expresion, c.agregado) {
            v.extend(todas_de(*id));
            continue;
        }
        let Some(nombre) = nombre else { continue };
        let base = match &c.expresion {
            Expresion::Columna(rc) => m
                .nodo(rc.nodo)
                .and_then(|n| columnas_nodo(cat, n).into_iter().find(|x| x.nombre.eq_ignore_ascii_case(&rc.columna))),
            _ => None,
        };
        let (tipo, nulable, origen) = match (c.agregado, base) {
            (None, Some(b)) => (b.tipo, b.nulable, b.origen),
            (Some(Agregado::Contar | Agregado::ContarDistintos), _) => ("entero".to_string(), false, None),
            (Some(Agregado::Media), _) => ("decimal".to_string(), true, None),
            (Some(_), Some(b)) => (b.tipo, true, None),
            (_, None) => (String::new(), true, None),
        };
        v.push(ColumnaNodo { nombre, tipo, nulable, en_clave_primaria: false, origen });
    }
    v
}

fn menciona(e: &Expresion, id: IdNodo) -> bool {
    match e {
        Expresion::Columna(rc) => rc.nodo == id,
        Expresion::Todas(Some(n)) => *n == id,
        _ => false,
    }
}

fn quitar_de_grupo(g: &mut GrupoCondiciones, id: IdNodo) {
    g.elementos.retain_mut(|e| match e {
        ElementoFiltro::Condicion(c) => {
            !(menciona(&c.izquierda, id) || matches!(&c.valor, ValorFiltro::Columna(rc) if rc.nodo == id))
        }
        ElementoFiltro::Grupo(sub) => {
            quitar_de_grupo(sub, id);
            !sub.elementos.is_empty()
        }
    });
}

fn grupo_tiene_agregados(g: &GrupoCondiciones) -> bool {
    g.elementos.iter().any(|e| match e {
        ElementoFiltro::Condicion(c) => c.agregado.is_some() && !c.desactivada,
        ElementoFiltro::Grupo(s) => grupo_tiene_agregados(s),
    })
}

/// Singular aproximado de un nombre de tabla en español o inglés
/// (`clientes` → `cliente`, `paises` → `pais`).
pub(crate) fn singular(n: &str) -> String {
    let l = n.to_lowercase();
    if let Some(r) = l.strip_suffix("ies") {
        return format!("{r}y");
    }
    for (suf, poner) in [("ces", "z"), ("ses", "s"), ("nes", "n"), ("les", "l"), ("res", "r"), ("des", "d")] {
        if let Some(r) = l.strip_suffix(suf)
            && r.len() > 2
        {
            return format!("{r}{poner}");
        }
    }
    l.strip_suffix('s').map(str::to_string).unwrap_or(l)
}

/// Uniones posibles entre `nueva` y las tablas ya presentes, según las
/// claves foráneas del catálogo (en los dos sentidos), de más a menos
/// probable. Si no hay claves foráneas, propone las que sugieren los
/// nombres (`pedidos.cliente_id` con `clientes.id`) sin marcarlas como
/// de clave foránea.
pub fn sugerir_uniones(catalogo: &Catalogo, modelo: &ModeloConsulta, nueva: IdNodo) -> Vec<Union> {
    let Some(n) = modelo.nodo(nueva) else {
        return Vec::new();
    };
    let mut v: Vec<(i32, Union)> = Vec::new();
    // Las tablas añadidas más recientemente primero.
    let otras: Vec<&NodoTabla> = modelo.tablas.iter().rev().filter(|o| o.id != nueva).collect();
    for (orden, o) in otras.iter().enumerate() {
        let orden = orden as i32;
        for (de_nueva, parejas) in foraneas_entre_nodos(catalogo, o, n) {
            // Primero las que salen de la tabla nueva (hija → madre).
            let peso = if de_nueva { 0 } else { 1 };
            v.push((peso * 100 + orden, Union { tipo: TipoUnion::Interna, izquierda: o.id, derecha: nueva, parejas, de_foranea: true }));
        }
    }
    if v.is_empty() && !n.es_subconsulta() {
        // Por nombres: <singular>_id o id_<singular> contra la clave primaria.
        let tn = catalogo.tabla(n.tabla.esquema.as_deref(), &n.tabla.nombre);
        for (orden, o) in otras.iter().enumerate() {
            if o.es_subconsulta() {
                continue;
            }
            let to = catalogo.tabla(o.tabla.esquema.as_deref(), &o.tabla.nombre);
            let (Some(tn), Some(to)) = (tn, to) else {
                continue;
            };
            let mut probar = |hija: &TablaCat, madre: &TablaCat, hija_es_nueva: bool| {
                let pk = madre.clave_primaria();
                let [pk] = pk.as_slice() else {
                    return;
                };
                let s = singular(&madre.tabla.nombre);
                for c in &hija.columnas {
                    let l = c.nombre.to_lowercase();
                    if l == format!("{s}_{pk}") || l == format!("{pk}_{s}") || l == format!("{s}{pk}") {
                        let parejas = if hija_es_nueva {
                            vec![(pk.to_string(), c.nombre.clone())]
                        } else {
                            vec![(c.nombre.clone(), pk.to_string())]
                        };
                        v.push((orden as i32, Union { tipo: TipoUnion::Interna, izquierda: o.id, derecha: nueva, parejas, de_foranea: false }));
                    }
                }
            };
            probar(tn, to, true);
            probar(to, tn, false);
        }
    }
    v.sort_by_key(|(p, _)| *p);
    v.into_iter().map(|(_, u)| u).collect()
}

/// Claves foráneas entre dos cajas, sean tablas o subconsultas: se buscan
/// entre las tablas reales de las que salen sus columnas y solo valen si
/// la caja deja ver todas las columnas de la clave. Devuelve si la clave
/// sale de `n` (hija → madre) y las parejas (columna de `o`, columna de
/// `n`) con los nombres que se ven desde fuera.
pub(crate) fn foraneas_entre_nodos(cat: &Catalogo, o: &NodoTabla, n: &NodoTabla) -> Vec<(bool, Vec<(String, String)>)> {
    let (co, cn) = (columnas_nodo(cat, o), columnas_nodo(cat, n));
    let bases = |cs: &[ColumnaNodo]| -> Vec<RefTabla> {
        let mut v: Vec<RefTabla> = Vec::new();
        for (t, _) in cs.iter().filter_map(|c| c.origen.as_ref()) {
            if !v.contains(t) {
                v.push(t.clone());
            }
        }
        v
    };
    let visible = |cs: &[ColumnaNodo], t: &RefTabla, col: &str| -> Option<String> {
        cs.iter()
            .find(|c| c.origen.as_ref().is_some_and(|(ot, oc)| ot == t && oc.eq_ignore_ascii_case(col)))
            .map(|c| c.nombre.clone())
    };
    let mut v = Vec::new();
    for bo in bases(&co) {
        for bn in bases(&cn) {
            for (origen, f) in cat.foraneas_entre(&bo, &bn) {
                // (columnas de o, columnas de n, la clave sale de n). Con la
                // misma tabla a los dos lados valen las dos orientaciones,
                // primero la hija nueva.
                let mut formas: Vec<(&[String], &[String], bool)> = Vec::new();
                if bo == bn {
                    formas.push((&f.columnas_destino, &f.columnas, true));
                    formas.push((&f.columnas, &f.columnas_destino, false));
                } else if *origen == bo {
                    formas.push((&f.columnas, &f.columnas_destino, false));
                } else {
                    formas.push((&f.columnas_destino, &f.columnas, true));
                }
                for (de_o, de_n, de_nueva) in formas {
                    let parejas: Option<Vec<(String, String)>> =
                        de_o.iter().zip(de_n).map(|(a, b)| Some((visible(&co, &bo, a)?, visible(&cn, &bn, b)?))).collect();
                    if let Some(p) = parejas.filter(|p| !p.is_empty())
                        && !v.iter().any(|(_, x)| x == &p)
                    {
                        v.push((de_nueva, p));
                    }
                }
            }
        }
    }
    v
}

/// Genera el SELECT del modelo para el dialecto, formateado en varias
/// líneas. Los identificadores se citan solo si hace falta.
///
/// Particularidades por dialecto:
///
/// * Límite: `LIMIT n OFFSET m`; en SQL Server `TOP (n)` o, con
///   desplazamiento, `OFFSET m ROWS FETCH NEXT n ROWS ONLY` (con
///   `ORDER BY (SELECT NULL)` si no hay orden). Un desplazamiento sin
///   límite es `LIMIT -1` en SQLite y `LIMIT 18446744073709551615` en
///   MySQL y MariaDB.
/// * Booleanos: `TRUE`/`FALSE` (PostgreSQL, MySQL, MariaDB) o `1`/`0`
///   (SQLite, SQL Server).
/// * Fechas escritas como texto ISO: en SQL Server `'2026-01-31'` pasa a
///   `'20260131'` y `'2026-01-31 10:00'` a `'2026-01-31T10:00'`, las
///   formas que no dependen del idioma de la sesión.
/// * `NULLS FIRST/LAST` solo existe en PostgreSQL y SQLite; en el resto se
///   emula ordenando antes por `CASE WHEN x IS NULL …`.
/// * FULL JOIN no existe en MySQL ni en MariaDB: [`crate::Error::NoSoportado`].
/// * En SQLite, una unión derecha se escribe como izquierda cambiando el
///   orden de las tablas cuando se puede (SQLite anterior a 3.39 no tiene
///   RIGHT JOIN) y la consulta no es `SELECT *` (cambiaría el orden de las
///   columnas).
/// * Los parámetros se escriben `:nombre`; la interfaz pide su valor al
///   ejecutar.
/// * Una condición con [`ValorFiltro::Ninguno`] y un operador de
///   comparación se escribe como su expresión sola (es una condición libre,
///   como `EXISTS (…)`).
pub fn generar_sql(modelo: &ModeloConsulta, dialecto: Dialecto) -> Result<String> {
    Generador::new(modelo, dialecto)?.sql()
}

struct Generador<'m> {
    m: &'m ModeloConsulta,
    d: Dialecto,
    varias: bool,
    /// Es una subconsulta: los agregados sin alias lo llevan automático y
    /// en SQL Server no puede llevar ORDER BY sin límite.
    sub: bool,
}

impl<'m> Generador<'m> {
    /// SQL de una subconsulta, sangrado para ir dentro de `( … )`.
    fn subconsulta(&self, n: &NodoTabla, s: &ModeloConsulta) -> Result<String> {
        let g = Generador::new(s, self.d).map_err(|e| Error::Invalido(format!("En la subconsulta {}: {}", n.alias, texto_error(&e))))?;
        let g = Generador { sub: true, ..g };
        if self.d == Dialecto::SqlServer && !s.orden.is_empty() && s.limite.is_none() && s.desplazamiento.is_none() {
            return Err(Error::Invalido(format!(
                "En la subconsulta {}: SQL Server no admite ORDER BY dentro de una subconsulta sin límite; quite el orden o ponga un límite",
                n.alias
            )));
        }
        let sql = g.sql().map_err(|e| Error::Invalido(format!("En la subconsulta {}: {}", n.alias, texto_error(&e))))?;
        Ok(format!("(\n{}\n  ) {}", sangrar(&sql, "    "), self.id(&n.alias)))
    }

    fn new(m: &'m ModeloConsulta, d: Dialecto) -> Result<Self> {
        if m.tablas.is_empty() {
            return Err(Error::Invalido("La consulta no tiene ninguna tabla".into()));
        }
        let mut vistos: Vec<&str> = Vec::new();
        for n in &m.tablas {
            if vistos.iter().any(|a| a.eq_ignore_ascii_case(&n.alias)) {
                return Err(Error::Invalido(format!("El alias «{}» está repetido", n.alias)));
            }
            vistos.push(&n.alias);
        }
        Ok(Generador { m, d, varias: m.tablas.len() > 1, sub: false })
    }

    fn nodo(&self, id: IdNodo) -> Result<&'m NodoTabla> {
        self.m.nodo(id).ok_or_else(|| Error::Invalido(format!("La tabla {id} ya no está en la consulta")))
    }

    fn id(&self, n: &str) -> String {
        self.d.citar_si_hace_falta(n)
    }

    fn columna(&self, rc: &RefColumna) -> Result<String> {
        let n = self.nodo(rc.nodo)?;
        Ok(if self.varias { format!("{}.{}", self.id(&n.alias), self.id(&rc.columna)) } else { self.id(&rc.columna) })
    }

    fn expresion(&self, e: &Expresion) -> Result<String> {
        Ok(match e {
            Expresion::Columna(rc) => self.columna(rc)?,
            Expresion::Todas(None) => "*".into(),
            Expresion::Todas(Some(id)) => {
                let n = self.nodo(*id)?;
                if self.varias { format!("{}.*", self.id(&n.alias)) } else { "*".into() }
            }
            Expresion::Libre(s) => s.trim().to_string(),
        })
    }

    fn con_agregado(&self, e: &Expresion, a: Option<Agregado>) -> Result<String> {
        let x = self.expresion(e)?;
        Ok(match a {
            None => x,
            Some(Agregado::Contar) => format!("COUNT({})", if matches!(e, Expresion::Todas(_)) { "*".into() } else { x }),
            Some(Agregado::ContarDistintos) => format!("COUNT(DISTINCT {x})"),
            Some(Agregado::Sumar) => format!("SUM({x})"),
            Some(Agregado::Media) => format!("AVG({x})"),
            Some(Agregado::Minimo) => format!("MIN({x})"),
            Some(Agregado::Maximo) => format!("MAX({x})"),
        })
    }

    fn sql(&self) -> Result<String> {
        let m = self.m;
        let d = self.d;
        let sqlserver = d.forma_limite() == FormaLimite::TopOffsetFetch;
        let mut s = String::from("SELECT");
        if m.distintas {
            s.push_str(" DISTINCT");
        }
        if sqlserver
            && let (Some(n), None) = (m.limite, m.desplazamiento)
        {
            s.push_str(&format!(" TOP ({n})"));
        }
        // Columnas.
        let mut cols = Vec::new();
        let nombres = nombres_salida(m);
        for (c, nombre) in m.columnas.iter().zip(nombres).filter(|(c, _)| c.visible) {
            let mut x = self.con_agregado(&c.expresion, c.agregado)?;
            let alias = match &c.alias {
                Some(a) if !a.trim().is_empty() => Some(a.trim().to_string()),
                // En una subconsulta, los agregados necesitan un nombre para
                // usarlos fuera.
                _ if self.sub && c.agregado.is_some() => nombre,
                _ => None,
            };
            if let Some(a) = alias {
                x.push_str(" AS ");
                x.push_str(&self.id(&a));
            }
            cols.push(x);
        }
        if cols.is_empty() {
            cols.push("*".into());
        }
        let en_linea = cols.join(", ");
        if cols.len() <= 3 && en_linea.len() <= 60 {
            s.push(' ');
            s.push_str(&en_linea);
        } else {
            s.push_str("\n  ");
            s.push_str(&cols.join(",\n  "));
        }
        // FROM y uniones.
        s.push_str("\nFROM ");
        s.push_str(&self.desde(cols.len() == 1 && cols[0] == "*")?);
        // WHERE
        if let Some(w) = self.grupo(&m.filtro, true)? {
            s.push_str("\nWHERE ");
            s.push_str(&w);
        }
        // GROUP BY
        let grupo = self.agrupacion()?;
        if !grupo.is_empty() {
            s.push_str("\nGROUP BY ");
            s.push_str(&grupo.join(", "));
        }
        if let Some(h) = self.grupo(&m.filtro_grupos, true)? {
            s.push_str("\nHAVING ");
            s.push_str(&h);
        }
        // ORDER BY
        let mut orden = Vec::new();
        for o in &m.orden {
            let x = self.con_agregado(&o.expresion, o.agregado)?;
            let dir = if o.descendente { " DESC" } else { "" };
            match o.nulos_primero {
                Some(p) if matches!(d, Dialecto::Postgres | Dialecto::Sqlite) => {
                    orden.push(format!("{x}{dir} NULLS {}", if p { "FIRST" } else { "LAST" }));
                }
                Some(p) => {
                    let (a, b) = if p { (0, 1) } else { (1, 0) };
                    orden.push(format!("CASE WHEN {x} IS NULL THEN {a} ELSE {b} END"));
                    orden.push(format!("{x}{dir}"));
                }
                None => orden.push(format!("{x}{dir}")),
            }
        }
        if sqlserver && m.desplazamiento.is_some() && orden.is_empty() {
            orden.push("(SELECT NULL)".into());
        }
        if !orden.is_empty() {
            s.push_str("\nORDER BY ");
            s.push_str(&orden.join(", "));
        }
        // Límite.
        match (sqlserver, m.limite, m.desplazamiento) {
            (true, _, Some(o)) => {
                s.push_str(&format!("\nOFFSET {o} ROWS"));
                if let Some(n) = m.limite {
                    s.push_str(&format!(" FETCH NEXT {n} ROWS ONLY"));
                }
            }
            (true, _, None) => {}
            (false, Some(n), None) => s.push_str(&format!("\nLIMIT {n}")),
            (false, Some(n), Some(o)) => s.push_str(&format!("\nLIMIT {n} OFFSET {o}")),
            (false, None, Some(o)) => match d {
                Dialecto::Postgres => s.push_str(&format!("\nOFFSET {o}")),
                Dialecto::Sqlite => s.push_str(&format!("\nLIMIT -1 OFFSET {o}")),
                _ => s.push_str(&format!("\nLIMIT 18446744073709551615 OFFSET {o}")),
            },
            (false, None, None) => {}
        }
        Ok(s)
    }

    /// Expresiones del GROUP BY.
    fn agrupacion(&self) -> Result<Vec<String>> {
        let m = self.m;
        if !m.agrupar.is_empty() {
            return m.agrupar.iter().map(|e| self.expresion(e)).collect();
        }
        if !m.agrupacion_automatica {
            return Ok(Vec::new());
        }
        let agregados = m.columnas.iter().any(|c| c.visible && c.agregado.is_some())
            || grupo_tiene_agregados(&m.filtro_grupos)
            || m.orden.iter().any(|o| o.agregado.is_some());
        if !agregados {
            return Ok(Vec::new());
        }
        let mut v = Vec::new();
        for c in m.columnas.iter().filter(|c| c.visible && c.agregado.is_none()) {
            match &c.expresion {
                Expresion::Todas(_) => {}
                Expresion::Libre(l) if parece_agregado(l) => {}
                e => {
                    let x = self.expresion(e)?;
                    if !v.contains(&x) {
                        v.push(x);
                    }
                }
            }
        }
        Ok(v)
    }

    /// FROM con las uniones.
    fn desde(&self, asterisco: bool) -> Result<String> {
        let m = self.m;
        let raices: Vec<IdNodo> = if self.d == Dialecto::Sqlite && !asterisco && m.uniones.iter().any(|u| u.tipo == TipoUnion::Derecha) {
            m.tablas.iter().map(|n| n.id).collect()
        } else {
            vec![m.tablas[0].id]
        };
        let mut primero = None;
        for r in raices {
            let (texto, derechas) = self.desde_raiz(r)?;
            if derechas == 0 {
                return Ok(texto);
            }
            primero.get_or_insert(texto);
        }
        Ok(primero.unwrap_or_default())
    }

    /// FROM empezando por `raiz`; devuelve también cuántas RIGHT JOIN usa.
    fn desde_raiz(&self, raiz: IdNodo) -> Result<(String, usize)> {
        let m = self.m;
        let tabla = |n: &NodoTabla| -> Result<String> {
            if let Some(sub) = &n.subconsulta {
                return self.subconsulta(n, sub);
            }
            let t = n.tabla.sql(self.d);
            Ok(if self.varias { format!("{t} {}", self.id(&n.alias)) } else { t })
        };
        let mut dentro: Vec<IdNodo> = vec![raiz];
        let mut usadas = vec![false; m.uniones.len()];
        let mut s = tabla(self.nodo(raiz)?)?;
        let mut derechas = 0;
        while dentro.len() < m.tablas.len() {
            let siguiente = m.uniones.iter().enumerate().find(|(i, u)| {
                !usadas[*i] && (dentro.contains(&u.izquierda) != dentro.contains(&u.derecha))
            });
            let Some((i, u)) = siguiente else {
                // Tabla sin unir: producto cartesiano explícito con coma.
                let Some(n) = m.tablas.iter().find(|n| !dentro.contains(&n.id)) else {
                    break;
                };
                s.push_str(", ");
                s.push_str(&tabla(n)?);
                dentro.push(n.id);
                continue;
            };
            usadas[i] = true;
            let nueva = if dentro.contains(&u.izquierda) { u.derecha } else { u.izquierda };
            let invertida = nueva == u.izquierda;
            let tipo = match (u.tipo, invertida) {
                (TipoUnion::Izquierda, true) => TipoUnion::Derecha,
                (TipoUnion::Derecha, true) => TipoUnion::Izquierda,
                (t, _) => t,
            };
            let nn = self.nodo(nueva)?;
            if tipo == TipoUnion::Completa && matches!(self.d, Dialecto::MySql | Dialecto::MariaDb) {
                return Err(Error::NoSoportado { operacion: "FULL OUTER JOIN".into(), dialecto: self.d });
            }
            let palabra = match tipo {
                TipoUnion::Interna => "JOIN",
                TipoUnion::Izquierda => "LEFT JOIN",
                TipoUnion::Derecha => {
                    derechas += 1;
                    "RIGHT JOIN"
                }
                TipoUnion::Completa => "FULL JOIN",
                TipoUnion::Cruzada => "CROSS JOIN",
            };
            s.push_str("\n  ");
            s.push_str(palabra);
            s.push(' ');
            s.push_str(&tabla(nn)?);
            if tipo == TipoUnion::Cruzada {
                dentro.push(nueva);
                continue;
            }
            // Condiciones: las de esta unión y las de otras entre la nueva y
            // las que ya están.
            let mut conds = self.condiciones_union(u)?;
            if conds.is_empty() {
                let a = self.nodo(u.izquierda)?;
                return Err(Error::Invalido(format!("La unión entre {} y {} no tiene columnas", a.alias, nn.alias)));
            }
            for (j, otra) in m.uniones.iter().enumerate() {
                if usadas[j] || otra.tipo == TipoUnion::Cruzada {
                    continue;
                }
                let toca = (otra.izquierda == nueva && dentro.contains(&otra.derecha))
                    || (otra.derecha == nueva && dentro.contains(&otra.izquierda));
                if toca {
                    usadas[j] = true;
                    conds.extend(self.condiciones_union(otra)?);
                }
            }
            s.push_str(" ON ");
            s.push_str(&conds.join(" AND "));
            dentro.push(nueva);
        }
        Ok((s, derechas))
    }

    fn condiciones_union(&self, u: &Union) -> Result<Vec<String>> {
        let a = self.nodo(u.izquierda)?;
        let b = self.nodo(u.derecha)?;
        Ok(u.parejas
            .iter()
            .map(|(x, y)| format!("{}.{} = {}.{}", self.id(&a.alias), self.id(x), self.id(&b.alias), self.id(y)))
            .collect())
    }

    /// Texto de un grupo de condiciones (`None` si no tiene ninguna
    /// activa). En el nivel superior las condiciones van en líneas.
    fn grupo(&self, g: &GrupoCondiciones, superior: bool) -> Result<Option<String>> {
        // (texto, es un grupo compuesto que necesita paréntesis)
        let mut partes: Vec<(String, bool)> = Vec::new();
        let activos_aqui = g.elementos.iter().filter(|e| !matches!(e, ElementoFiltro::Condicion(c) if c.desactivada)).count();
        let hereda = superior && activos_aqui == 1 && !g.negado;
        for e in &g.elementos {
            match e {
                ElementoFiltro::Condicion(c) if c.desactivada => {}
                ElementoFiltro::Condicion(c) => partes.push((self.condicion(c)?, false)),
                ElementoFiltro::Grupo(sub) => {
                    if let Some(x) = self.grupo(sub, hereda)? {
                        let activos = sub
                            .elementos
                            .iter()
                            .filter(|e| !matches!(e, ElementoFiltro::Condicion(c) if c.desactivada))
                            .count();
                        partes.push((x, activos > 1 && !sub.negado));
                    }
                }
            }
        }
        if partes.len() == 1 && !g.negado {
            // Un único elemento: no hacen falta paréntesis.
            let (x, _) = partes.remove(0);
            return Ok(Some(x));
        }
        let partes: Vec<String> = partes.into_iter().map(|(x, p)| if p { format!("({x})") } else { x }).collect();
        if partes.is_empty() {
            return Ok(None);
        }
        let conector = match g.conector {
            Conector::Y => "AND",
            Conector::O => "OR",
        };
        let sep = if superior && !g.negado { format!("\n  {conector} ") } else { format!(" {conector} ") };
        let unido = partes.join(&sep);
        Ok(Some(if g.negado { format!("NOT ({unido})") } else { unido }))
    }

    fn condicion(&self, c: &Condicion) -> Result<String> {
        let l = self.con_agregado(&c.izquierda, c.agregado)?;
        let comparar = |op: &str| -> Result<String> {
            if matches!(c.valor, ValorFiltro::Ninguno) {
                return Ok(l.clone());
            }
            Ok(format!("{l} {op} {}", self.valor(&c.valor)?))
        };
        match c.operador {
            Operador::Igual => comparar("="),
            Operador::Distinto => comparar("<>"),
            Operador::Menor => comparar("<"),
            Operador::MenorIgual => comparar("<="),
            Operador::Mayor => comparar(">"),
            Operador::MayorIgual => comparar(">="),
            Operador::Como => comparar("LIKE"),
            Operador::Contiene | Operador::EmpiezaPor | Operador::TerminaEn => {
                let (antes, despues) = match c.operador {
                    Operador::Contiene => (true, true),
                    Operador::EmpiezaPor => (false, true),
                    _ => (true, false),
                };
                match &c.valor {
                    ValorFiltro::Texto(t) => {
                        let mut p = String::new();
                        if antes {
                            p.push('%');
                        }
                        p.push_str(&escapar_like(t));
                        if despues {
                            p.push('%');
                        }
                        Ok(format!("{l} LIKE {} ESCAPE {}", self.d.literal_texto(&p), self.d.literal_texto("\\")))
                    }
                    ValorFiltro::Ninguno | ValorFiltro::Lista(_) | ValorFiltro::Rango(..) | ValorFiltro::Booleano(_) => {
                        Err(Error::Invalido("«contiene» necesita un texto".into()))
                    }
                    otro => {
                        let v = self.valor(otro)?;
                        let mut partes: Vec<&str> = Vec::new();
                        if antes {
                            partes.push("'%'");
                        }
                        partes.push(&v);
                        if despues {
                            partes.push("'%'");
                        }
                        Ok(format!("{l} LIKE {}", self.d.concatenar(&partes)))
                    }
                }
            }
            Operador::En | Operador::NoEn => {
                let no = if c.operador == Operador::NoEn { "NOT " } else { "" };
                let lista = match &c.valor {
                    ValorFiltro::Lista(v) if v.is_empty() => {
                        return Err(Error::Invalido("La lista de valores está vacía".into()));
                    }
                    ValorFiltro::Lista(v) => v.iter().map(|x| self.elemento(x)).collect::<Vec<_>>().join(", "),
                    ValorFiltro::Ninguno => return Err(Error::Invalido("Falta la lista de valores".into())),
                    otro => self.valor(otro)?,
                };
                Ok(format!("{l} {no}IN ({lista})"))
            }
            Operador::Entre => match &c.valor {
                ValorFiltro::Rango(a, b) => Ok(format!("{l} BETWEEN {} AND {}", self.elemento(a), self.elemento(b))),
                _ => Err(Error::Invalido("«entre» necesita dos valores".into())),
            },
            Operador::EsNulo => Ok(format!("{l} IS NULL")),
            Operador::NoEsNulo => Ok(format!("{l} IS NOT NULL")),
        }
    }

    /// Elemento de una lista o de un rango: número si lo parece, texto si
    /// no.
    fn elemento(&self, x: &str) -> String {
        if parece_numero(x) { x.trim().to_string() } else { self.texto(x) }
    }

    fn texto(&self, t: &str) -> String {
        if self.d == Dialecto::SqlServer
            && let Some(f) = fecha_sqlserver(t)
        {
            return self.d.literal_texto(&f);
        }
        self.d.literal_texto(t)
    }

    fn valor(&self, v: &ValorFiltro) -> Result<String> {
        Ok(match v {
            ValorFiltro::Ninguno => "NULL".into(),
            ValorFiltro::Texto(t) => self.texto(t),
            ValorFiltro::Numero(n) => {
                if !es_numero(n) {
                    return Err(Error::Invalido(format!("«{n}» no es un número")));
                }
                n.trim().to_string()
            }
            ValorFiltro::Booleano(b) => self.d.literal_booleano(*b).to_string(),
            ValorFiltro::Lista(l) => l.iter().map(|x| self.elemento(x)).collect::<Vec<_>>().join(", "),
            ValorFiltro::Rango(a, b) => format!("{} AND {}", self.elemento(a), self.elemento(b)),
            ValorFiltro::Columna(rc) => self.columna(rc)?,
            ValorFiltro::Parametro(p) => {
                if p.is_empty() || !p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    return Err(Error::Invalido(format!("«{p}» no vale como nombre de parámetro")));
                }
                format!(":{p}")
            }
            ValorFiltro::Libre(s) => s.trim().to_string(),
        })
    }
}

/// Sangra cada línea de un SQL, salvo los saltos de línea que están dentro
/// de un literal o de un identificador citado (`'…'`, `"…"`, `` `…` ``,
/// `[…]`), que forman parte del valor.
fn sangrar(sql: &str, prefijo: &str) -> String {
    let mut r = String::with_capacity(sql.len() + 64);
    r.push_str(prefijo);
    let mut cierre: Option<char> = None;
    let mut it = sql.chars().peekable();
    while let Some(c) = it.next() {
        r.push(c);
        match cierre {
            Some(f) if c == f => {
                // Una comilla doble es una comilla escapada.
                if it.peek() == Some(&f) && f != ']' {
                    r.push(it.next().unwrap_or(f));
                } else {
                    cierre = None;
                }
            }
            Some(_) => {}
            None => match c {
                '\'' | '"' | '`' => cierre = Some(c),
                '[' => cierre = Some(']'),
                '\n' => r.push_str(prefijo),
                _ => {}
            },
        }
    }
    r
}

fn texto_error(e: &Error) -> String {
    match e {
        Error::Invalido(t) => t.clone(),
        otro => otro.to_string(),
    }
}

fn parece_agregado(s: &str) -> bool {
    let u = s.to_uppercase().replace(' ', "");
    ["COUNT(", "SUM(", "AVG(", "MIN(", "MAX("].iter().any(|a| u.contains(a))
}

/// ¿Es un número SQL (entero o decimal, con signo y exponente)?
pub(crate) fn es_numero(s: &str) -> bool {
    let s = s.trim();
    let s = s.strip_prefix(['-', '+']).unwrap_or(s);
    if s.is_empty() {
        return false;
    }
    let (mantisa, exp) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let mut puntos = 0;
    let mut digitos = 0;
    for c in mantisa.chars() {
        match c {
            '0'..='9' => digitos += 1,
            '.' => puntos += 1,
            _ => return false,
        }
    }
    if digitos == 0 || puntos > 1 {
        return false;
    }
    match exp {
        None => true,
        Some(e) => {
            let e = e.strip_prefix(['-', '+']).unwrap_or(e);
            !e.is_empty() && e.chars().all(|c| c.is_ascii_digit())
        }
    }
}

/// ¿Se escribe como número en una lista? Los que empiezan por cero (códigos
/// postales, teléfonos) se dejan como texto.
pub(crate) fn parece_numero(s: &str) -> bool {
    let t = s.trim();
    let sin_signo = t.strip_prefix('-').unwrap_or(t);
    es_numero(t) && !(sin_signo.len() > 1 && sin_signo.starts_with('0') && !sin_signo.starts_with("0."))
}

/// Escapa `\`, `%` y `_` para un patrón LIKE con `ESCAPE '\'`.
pub(crate) fn escapar_like(s: &str) -> String {
    let mut r = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        if matches!(c, '\\' | '%' | '_') {
            r.push('\\');
        }
        r.push(c);
    }
    r
}

/// Fecha ISO en la forma que SQL Server entiende igual con cualquier idioma:
/// `AAAA-MM-DD` → `AAAAMMDD`; `AAAA-MM-DD HH:MM[:SS]` → con `T`.
fn fecha_sqlserver(t: &str) -> Option<String> {
    let b = t.as_bytes();
    let es_fecha = |b: &[u8]| {
        b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    };
    if es_fecha(b) {
        return Some(format!("{}{}{}", &t[0..4], &t[5..7], &t[8..10]));
    }
    if b.len() >= 16 && es_fecha(&b[..10]) && b[10] == b' ' && b[13] == b':' {
        return Some(format!("{}T{}", &t[..10], &t[11..]));
    }
    None
}

/// Marca del comentario con el modelo guardado al final del SQL.
const MARCA_MODELO: &str = "-- dbcontroler:modelo ";

/// Añade al SQL el comentario final con el modelo en JSON para poder
/// reabrirlo en el constructor con las mismas posiciones.
pub fn anotar_modelo(sql: &str, modelo: &ModeloConsulta) -> String {
    let base = quitar_anotacion(sql);
    let json = serde_json::to_string(modelo).unwrap_or_default();
    format!("{}\n{MARCA_MODELO}{json}\n", base.trim_end())
}

/// Modelo guardado en el comentario final, si lo hay y se puede leer.
pub fn modelo_anotado(sql: &str) -> Option<ModeloConsulta> {
    let linea = sql.lines().rev().find(|l| !l.trim().is_empty())?;
    let json = linea.trim().strip_prefix(MARCA_MODELO.trim_end())?;
    serde_json::from_str(json.trim()).ok()
}

/// El SQL sin el comentario final del modelo.
pub fn quitar_anotacion(sql: &str) -> &str {
    match sql.rfind(MARCA_MODELO.trim_end()) {
        Some(i) if sql[i..].lines().count() <= 1 => sql[..i].trim_end(),
        _ => sql,
    }
}

/// Construye el modelo a partir de un SELECT. Las posiciones del lienzo se
/// reparten en rejilla. Con catálogo, marca las uniones que siguen claves
/// foráneas y resuelve los esquemas omitidos.
///
/// Si el SQL lleva el comentario final del modelo ([`anotar_modelo`]) y
/// el SELECT sigue siendo el que genera ese modelo, se devuelve el modelo
/// guardado (con sus posiciones).
pub fn desde_sql(dialecto: Dialecto, sql: &str, catalogo: Option<&Catalogo>) -> Result<ModeloConsulta> {
    let texto = quitar_anotacion(sql);
    if let Some(m) = modelo_anotado(sql)
        && generar_sql(&m, dialecto).is_ok_and(|g| en_una_linea(dialecto, &g) == en_una_linea(dialecto, texto.trim().trim_end_matches(';')))
    {
        return Ok(m);
    }
    let sentencias = Parser::parse_sql(dialecto.analizador().as_ref(), texto).map_err(|e| {
        let m = e.to_string();
        Error::Sintaxis { mensaje: m.trim_start_matches("sql parser error: ").to_string(), posicion: Posicion::default(), rango: None }
    })?;
    let q = match sentencias.as_slice() {
        [] => return Err(Error::Invalido("No hay ninguna consulta".into())),
        [Statement::Query(q)] => q,
        [_] => return Err(Error::NoRepresentable("solo se pueden abrir consultas SELECT".into())),
        _ => return Err(Error::NoRepresentable("hay varias sentencias; deje solo el SELECT".into())),
    };
    Lector { d: dialecto, cat: catalogo, m: ModeloConsulta { agrupacion_automatica: true, ..Default::default() }, sub: false }.consulta(q)
}

/// Pasa de AST a modelo.
struct Lector<'c> {
    d: Dialecto,
    cat: Option<&'c Catalogo>,
    m: ModeloConsulta,
    /// Lee una subconsulta de FROM.
    sub: bool,
}

fn no_rep<T>(motivo: &str) -> Result<T> {
    Err(Error::NoRepresentable(motivo.to_string()))
}

impl Lector<'_> {
    fn consulta(mut self, q: &Query) -> Result<ModeloConsulta> {
        if q.with.is_some() {
            return no_rep("las consultas con WITH (CTE)");
        }
        if !q.locks.is_empty() || q.for_clause.is_some() {
            return no_rep("FOR UPDATE / FOR XML");
        }
        let s = match q.body.as_ref() {
            SetExpr::Select(s) => s,
            SetExpr::SetOperation { .. } => return no_rep("UNION, EXCEPT o INTERSECT"),
            SetExpr::Query(_) => return no_rep("una consulta entre paréntesis"),
            _ => return no_rep("solo se pueden abrir consultas SELECT"),
        };
        if s.into.is_some() {
            return no_rep("SELECT … INTO");
        }
        if !s.lateral_views.is_empty() || s.qualify.is_some() || !s.named_window.is_empty() || s.prewhere.is_some() {
            return no_rep("cláusulas propias de otros motores (QUALIFY, WINDOW…)");
        }
        match &s.distinct {
            None | Some(Distinct::All) => {}
            Some(Distinct::Distinct) => self.m.distintas = true,
            Some(Distinct::On(_)) => return no_rep("DISTINCT ON"),
        }
        // Tablas.
        if s.from.is_empty() {
            return no_rep("una consulta sin FROM");
        }
        for twj in &s.from {
            let primero = self.tabla(&twj.relation)?;
            let mut anterior = primero;
            for j in &twj.joins {
                let nueva = self.tabla(&j.relation)?;
                self.union(j, anterior, nueva)?;
                anterior = nueva;
            }
        }
        // Columnas de salida.
        let solo_asterisco = matches!(s.projection.as_slice(), [SelectItem::Wildcard(_)]);
        if !solo_asterisco {
            for item in &s.projection {
                let (expresion, agregado, alias) = match item {
                    SelectItem::Wildcard(_) => (Expresion::Todas(None), None, None),
                    SelectItem::QualifiedWildcard(SelectItemQualifiedWildcardKind::ObjectName(n), _) => {
                        let id = self.nodo_por_nombre(n).ok_or_else(|| Error::NoRepresentable(format!("{n}.* no es de ninguna tabla")))?;
                        (Expresion::Todas(Some(id)), None, None)
                    }
                    SelectItem::UnnamedExpr(e) => {
                        let (x, a) = self.expresion_agregada(e);
                        // En una subconsulta, un agregado sin alias se ve
                        // fuera con el nombre que le da el motor: se fija
                        // para que el generador no le ponga otro.
                        let alias = match (self.sub, a, e) {
                            (true, Some(_), Expr::Function(f)) => match self.d {
                                Dialecto::Postgres => f.name.0.last().and_then(|p| p.as_ident()).map(|i| i.value.to_lowercase()),
                                Dialecto::SqlServer => None,
                                _ => Some(e.to_string()),
                            },
                            _ => None,
                        };
                        (x, a, alias)
                    }
                    SelectItem::ExprWithAlias { expr, alias } => {
                        let (x, a) = self.expresion_agregada(expr);
                        (x, a, Some(alias.value.clone()))
                    }
                    _ => return no_rep("esa forma de columna"),
                };
                self.m.columnas.push(ColumnaSalida { expresion, agregado, alias, visible: true });
            }
        }
        // WHERE
        if let Some(w) = &s.selection {
            self.m.filtro = self.grupo(w)?;
        }
        // GROUP BY
        let mut agrupar = Vec::new();
        match &s.group_by {
            GroupByExpr::All(_) => return no_rep("GROUP BY ALL"),
            GroupByExpr::Expressions(v, modificadores) => {
                if !modificadores.is_empty() {
                    return no_rep("GROUP BY … WITH ROLLUP");
                }
                for e in v {
                    if matches!(e, Expr::Rollup(_) | Expr::Cube(_) | Expr::GroupingSets(_)) {
                        return no_rep("ROLLUP, CUBE o GROUPING SETS");
                    }
                    agrupar.push(self.expresion(e));
                }
            }
        }
        if let Some(h) = &s.having {
            self.m.filtro_grupos = self.grupo(h)?;
        }
        // ORDER BY
        let mut orden_nulo = false;
        if let Some(ob) = &q.order_by {
            match &ob.kind {
                OrderByKind::All(_) => return no_rep("ORDER BY ALL"),
                OrderByKind::Expressions(v) => {
                    for o in v {
                        if matches!(&o.expr, Expr::Subquery(sq) if sq.to_string().eq_ignore_ascii_case("SELECT NULL")) {
                            orden_nulo = true;
                            continue;
                        }
                        if matches!(o.options.sort, Some(OrderBySort::Using(_))) {
                            return no_rep("ORDER BY … USING");
                        }
                        let (expresion, agregado) = self.expresion_agregada(&o.expr);
                        self.m.orden.push(Orden {
                            expresion,
                            agregado,
                            descendente: matches!(o.options.sort, Some(OrderBySort::Desc)),
                            nulos_primero: o.options.nulls_first,
                        });
                    }
                }
            }
        }
        let _ = orden_nulo;
        // Límite.
        if let Some(t) = &s.top {
            if t.percent || t.with_ties {
                return no_rep("TOP … PERCENT o WITH TIES");
            }
            self.m.limite = match &t.quantity {
                Some(TopQuantity::Constant(n)) => Some(*n),
                Some(TopQuantity::Expr(e)) => Some(numero_entero(e).ok_or_else(|| Error::NoRepresentable("TOP con una expresión".into()))?),
                None => None,
            };
        }
        match &q.limit_clause {
            None => {}
            Some(LimitClause::LimitOffset { limit, offset, limit_by }) => {
                if !limit_by.is_empty() {
                    return no_rep("LIMIT BY");
                }
                if let Some(l) = limit {
                    self.m.limite = limite_de(l)?;
                }
                if let Some(o) = offset {
                    self.m.desplazamiento = Some(numero_entero(&o.value).ok_or_else(|| Error::NoRepresentable("OFFSET con una expresión".into()))?);
                }
            }
            Some(LimitClause::OffsetCommaLimit { offset, limit }) => {
                self.m.limite = limite_de(limit)?;
                self.m.desplazamiento = Some(numero_entero(offset).ok_or_else(|| Error::NoRepresentable("LIMIT con una expresión".into()))?);
            }
        }
        if let Some(f) = &q.fetch {
            if f.percent || f.with_ties {
                return no_rep("FETCH … PERCENT o WITH TIES");
            }
            if let Some(e) = &f.quantity {
                self.m.limite = Some(numero_entero(e).ok_or_else(|| Error::NoRepresentable("FETCH con una expresión".into()))?);
            }
        }
        // Agrupación automática o explícita.
        let auto = self.agrupacion_automatica();
        let hay_agregados = self.m.columnas.iter().any(|c| c.agregado.is_some())
            || grupo_tiene_agregados(&self.m.filtro_grupos)
            || self.m.orden.iter().any(|o| o.agregado.is_some());
        if agrupar.is_empty() {
            // Sin GROUP BY: si con agregados hubiera que agrupar algo, la
            // agrupación automática cambiaría la consulta.
            self.m.agrupacion_automatica = !(hay_agregados && !auto.is_empty());
        } else if hay_agregados && agrupar == auto {
            self.m.agrupacion_automatica = true;
        } else {
            self.m.agrupacion_automatica = false;
            self.m.agrupar = agrupar;
        }
        Ok(self.m)
    }

    fn agrupacion_automatica(&self) -> Vec<Expresion> {
        let mut v: Vec<Expresion> = Vec::new();
        for c in self.m.columnas.iter().filter(|c| c.visible && c.agregado.is_none()) {
            match &c.expresion {
                Expresion::Todas(_) => {}
                Expresion::Libre(l) if parece_agregado(l) => {}
                e => {
                    if !v.contains(e) {
                        v.push(e.clone());
                    }
                }
            }
        }
        v
    }

    fn tabla(&mut self, f: &TableFactor) -> Result<IdNodo> {
        if let TableFactor::Derived { lateral, subquery, alias, .. } = f {
            if *lateral {
                return no_rep("subconsultas LATERAL");
            }
            let Some(alias) = alias else {
                return no_rep("una subconsulta en FROM sin alias");
            };
            if !alias.columns.is_empty() {
                return no_rep("alias con lista de columnas");
            }
            let dentro = Lector { d: self.d, cat: self.cat, m: ModeloConsulta { agrupacion_automatica: true, ..Default::default() }, sub: true }
                .consulta(subquery)
                .map_err(|e| match e {
                    Error::NoRepresentable(m) => Error::NoRepresentable(format!("{m} (en la subconsulta {})", alias.name.value)),
                    otro => otro,
                })?;
            let i = self.m.tablas.len();
            let id = self.m.id_libre();
            self.m.tablas.push(NodoTabla {
                id,
                tabla: RefTabla::new(None, &alias.name.value),
                alias: alias.name.value.clone(),
                x: 40.0 + (i % 3) as f32 * 280.0,
                y: 40.0 + (i / 3) as f32 * 240.0,
                plegada: false,
                subconsulta: Some(Box::new(dentro)),
            });
            return Ok(id);
        }
        let TableFactor::Table { name, alias, args, .. } = f else {
            return match f {
                TableFactor::NestedJoin { .. } => no_rep("uniones entre paréntesis"),
                _ => no_rep("ese tipo de origen de filas"),
            };
        };
        if args.is_some() {
            return no_rep("funciones de tabla en FROM");
        }
        let partes: Vec<&str> = name.0.iter().filter_map(|p| p.as_ident()).map(|i| i.value.as_str()).collect();
        // `base.esquema.tabla` solo si la base es la del catálogo (el
        // constructor trabaja sobre una base).
        let partes: Vec<&str> = match partes.as_slice() {
            [b, resto @ ..] if resto.len() == 2 && self.cat.is_some_and(|c| c.base.is_some() && c.es_su_base(b)) => resto.to_vec(),
            _ => partes,
        };
        let Some(nombre) = partes.last().copied() else {
            return no_rep("un nombre de tabla vacío");
        };
        if partes.len() > 2 {
            return no_rep("tablas de otra base de datos (nombre con tres partes)");
        }
        let esquema = if partes.len() == 2 { Some(partes[0]) } else { None };
        let tabla = self
            .cat
            .and_then(|c| c.tabla(esquema, nombre))
            .map(|t| t.tabla.clone())
            .unwrap_or_else(|| RefTabla::new(esquema, nombre));
        let existentes: Vec<String> = self.m.tablas.iter().map(|n| n.alias.clone()).collect();
        let alias = match alias {
            Some(a) => {
                if !a.columns.is_empty() {
                    return no_rep("alias con lista de columnas");
                }
                a.name.value.clone()
            }
            None => alias_para(&tabla.nombre, &existentes),
        };
        let i = self.m.tablas.len();
        let id = self.m.id_libre();
        self.m.tablas.push(NodoTabla {
            id,
            tabla,
            alias,
            x: 40.0 + (i % 3) as f32 * 280.0,
            y: 40.0 + (i / 3) as f32 * 240.0,
            plegada: false,
            subconsulta: None,
        });
        Ok(id)
    }

    fn union(&mut self, j: &Join, anterior: IdNodo, nueva: IdNodo) -> Result<()> {
        use JoinOperator as J;
        let (tipo, restr) = match &j.join_operator {
            J::Join(c) | J::Inner(c) => (TipoUnion::Interna, c),
            J::Left(c) | J::LeftOuter(c) => (TipoUnion::Izquierda, c),
            J::Right(c) | J::RightOuter(c) => (TipoUnion::Derecha, c),
            J::FullOuter(c) => (TipoUnion::Completa, c),
            J::CrossJoin(c) => (TipoUnion::Cruzada, c),
            _ => return no_rep("ese tipo de unión (APPLY, SEMI, ANTI…)"),
        };
        match restr {
            JoinConstraint::None => {
                self.m.uniones.push(Union { tipo: TipoUnion::Cruzada, izquierda: anterior, derecha: nueva, parejas: vec![], de_foranea: false });
            }
            JoinConstraint::Natural => return no_rep("NATURAL JOIN"),
            JoinConstraint::Using(cols) => {
                let parejas: Vec<(String, String)> = cols
                    .iter()
                    .filter_map(|c| c.0.last().and_then(|p| p.as_ident()).map(|i| (i.value.clone(), i.value.clone())))
                    .collect();
                let de_foranea = self.es_foranea(anterior, nueva, &parejas);
                self.m.uniones.push(Union { tipo, izquierda: anterior, derecha: nueva, parejas, de_foranea });
            }
            JoinConstraint::On(e) => {
                // Igualdades entre columnas de la tabla nueva y otras.
                let mut por_nodo: Vec<(IdNodo, Vec<(String, String)>)> = Vec::new();
                for c in conjunciones_de(e) {
                    let Expr::BinaryOp { left, op: BinaryOperator::Eq, right } = c else {
                        return Err(Error::NoRepresentable(format!("la condición de unión «{c}» no es una igualdad entre columnas")));
                    };
                    let (Some(a), Some(b)) = (self.columna(left), self.columna(right)) else {
                        return Err(Error::NoRepresentable(format!("la condición de unión «{c}» no es una igualdad entre columnas")));
                    };
                    let (otra, de_otra, de_nueva) = if b.nodo == nueva && a.nodo != nueva {
                        (a.nodo, a.columna, b.columna)
                    } else if a.nodo == nueva && b.nodo != nueva {
                        (b.nodo, b.columna, a.columna)
                    } else {
                        return Err(Error::NoRepresentable(format!("la condición de unión «{c}» no relaciona la tabla nueva")));
                    };
                    match por_nodo.iter_mut().find(|(n, _)| *n == otra) {
                        Some((_, v)) => v.push((de_otra, de_nueva)),
                        None => por_nodo.push((otra, vec![(de_otra, de_nueva)])),
                    }
                }
                for (otra, parejas) in por_nodo {
                    let de_foranea = self.es_foranea(otra, nueva, &parejas);
                    self.m.uniones.push(Union { tipo, izquierda: otra, derecha: nueva, parejas, de_foranea });
                }
            }
        }
        Ok(())
    }

    fn es_foranea(&self, a: IdNodo, b: IdNodo, parejas: &[(String, String)]) -> bool {
        let (Some(cat), Some(na), Some(nb)) = (self.cat, self.m.nodo(a), self.m.nodo(b)) else {
            return false;
        };
        let normal = |p: &[(String, String)]| {
            let mut v: Vec<(String, String)> = p.iter().map(|(x, y)| (x.to_lowercase(), y.to_lowercase())).collect();
            v.sort();
            v
        };
        let pa = normal(parejas);
        foraneas_entre_nodos(cat, na, nb).into_iter().any(|(_, p)| normal(&p) == pa)
    }

    fn nodo_por_nombre(&self, n: &ObjectName) -> Option<IdNodo> {
        let p = n.0.last()?.as_ident()?;
        self.nodo_por_calificador(&p.value)
    }

    fn nodo_por_calificador(&self, q: &str) -> Option<IdNodo> {
        self.m
            .tablas
            .iter()
            .find(|t| t.alias == q)
            .or_else(|| self.m.tablas.iter().find(|t| t.alias.eq_ignore_ascii_case(q)))
            .or_else(|| self.m.tablas.iter().find(|t| t.tabla.nombre.eq_ignore_ascii_case(q)))
            .map(|t| t.id)
    }

    /// Columna de una tabla del modelo, si la expresión lo es.
    fn columna(&self, e: &Expr) -> Option<RefColumna> {
        match e {
            Expr::Identifier(id) if id.quote_style != Some('\'') => {
                if self.m.tablas.len() == 1 {
                    return Some(RefColumna { nodo: self.m.tablas[0].id, columna: id.value.clone() });
                }
                let cat = self.cat?;
                let v: Vec<IdNodo> = self
                    .m
                    .tablas
                    .iter()
                    .filter(|n| columnas_nodo(cat, n).iter().any(|c| c.nombre.eq_ignore_ascii_case(&id.value)))
                    .map(|n| n.id)
                    .collect();
                match v.as_slice() {
                    [n] => Some(RefColumna { nodo: *n, columna: id.value.clone() }),
                    _ => None,
                }
            }
            Expr::CompoundIdentifier(ids) if ids.len() == 2 || ids.len() == 3 => {
                let q = &ids[ids.len() - 2].value;
                let nodo = self.nodo_por_calificador(q)?;
                Some(RefColumna { nodo, columna: ids[ids.len() - 1].value.clone() })
            }
            Expr::Nested(x) => self.columna(x),
            _ => None,
        }
    }

    fn expresion(&self, e: &Expr) -> Expresion {
        match self.columna(e) {
            Some(rc) if !matches!(e, Expr::Nested(_)) => Expresion::Columna(rc),
            _ => Expresion::Libre(e.to_string()),
        }
    }

    /// Expresión con su agregado, si es COUNT/SUM/AVG/MIN/MAX de algo.
    fn expresion_agregada(&self, e: &Expr) -> (Expresion, Option<Agregado>) {
        if let Expr::Function(f) = e
            && f.over.is_none()
            && f.filter.is_none()
            && f.within_group.is_empty()
            && let FunctionArguments::List(l) = &f.args
            && l.clauses.is_empty()
            && let [arg] = l.args.as_slice()
        {
            let nombre = f.name.0.last().and_then(|p| p.as_ident()).map(|i| i.value.to_uppercase()).unwrap_or_default();
            let distinto = matches!(l.duplicate_treatment, Some(DuplicateTreatment::Distinct));
            let agregado = match (nombre.as_str(), distinto) {
                ("COUNT", false) => Some(Agregado::Contar),
                ("COUNT", true) => Some(Agregado::ContarDistintos),
                ("SUM", false) => Some(Agregado::Sumar),
                ("AVG", false) => Some(Agregado::Media),
                ("MIN", false) => Some(Agregado::Minimo),
                ("MAX", false) => Some(Agregado::Maximo),
                _ => None,
            };
            if let Some(a) = agregado {
                match arg {
                    FunctionArg::Unnamed(FunctionArgExpr::Wildcard) if a == Agregado::Contar => {
                        return (Expresion::Todas(None), Some(a));
                    }
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => return (self.expresion(x), Some(a)),
                    _ => {}
                }
            }
        }
        (self.expresion(e), None)
    }

    /// Árbol de condiciones de un WHERE o HAVING.
    fn grupo(&self, e: &Expr) -> Result<GrupoCondiciones> {
        match e {
            Expr::BinaryOp { op: BinaryOperator::And, .. } => self.cadena(e, BinaryOperator::And, Conector::Y),
            Expr::BinaryOp { op: BinaryOperator::Or, .. } => self.cadena(e, BinaryOperator::Or, Conector::O),
            Expr::UnaryOp { op: UnaryOperator::Not, expr } if matches!(expr.as_ref(), Expr::Nested(_)) => {
                let Expr::Nested(dentro) = expr.as_ref() else { unreachable!() };
                let mut g = self.grupo(dentro)?;
                if g.negado {
                    // NOT (NOT (…)): se deja como grupo dentro de otro.
                    g = GrupoCondiciones { conector: Conector::Y, negado: false, elementos: vec![ElementoFiltro::Grupo(g)] };
                }
                g.negado = true;
                Ok(g)
            }
            Expr::Nested(dentro) => self.grupo(dentro),
            otro => Ok(GrupoCondiciones { conector: Conector::Y, negado: false, elementos: vec![self.elemento(otro)?] }),
        }
    }

    fn cadena(&self, e: &Expr, op: BinaryOperator, conector: Conector) -> Result<GrupoCondiciones> {
        let mut partes = Vec::new();
        aplanar(e, &op, &mut partes);
        let elementos = partes.into_iter().map(|p| self.elemento(p)).collect::<Result<Vec<_>>>()?;
        Ok(GrupoCondiciones { conector, negado: false, elementos })
    }

    fn elemento(&self, e: &Expr) -> Result<ElementoFiltro> {
        match e {
            Expr::Nested(dentro)
                if matches!(dentro.as_ref(), Expr::BinaryOp { op: BinaryOperator::And | BinaryOperator::Or, .. }) =>
            {
                Ok(ElementoFiltro::Grupo(self.grupo(dentro)?))
            }
            Expr::UnaryOp { op: UnaryOperator::Not, expr } if matches!(expr.as_ref(), Expr::Nested(_)) => {
                Ok(ElementoFiltro::Grupo(self.grupo(e)?))
            }
            Expr::BinaryOp { op: BinaryOperator::And | BinaryOperator::Or, .. } => Ok(ElementoFiltro::Grupo(self.grupo(e)?)),
            otro => Ok(ElementoFiltro::Condicion(self.condicion(otro))),
        }
    }

    fn condicion(&self, e: &Expr) -> Condicion {
        let libre = || Condicion {
            izquierda: Expresion::Libre(e.to_string()),
            agregado: None,
            operador: Operador::Igual,
            valor: ValorFiltro::Ninguno,
            desactivada: false,
        };
        let simple = |izq: &Expr, operador: Operador, valor: ValorFiltro| {
            let (izquierda, agregado) = self.expresion_agregada(izq);
            Condicion { izquierda, agregado, operador, valor, desactivada: false }
        };
        match e {
            Expr::BinaryOp { left, op, right } => {
                let operador = match op {
                    BinaryOperator::Eq => Operador::Igual,
                    BinaryOperator::NotEq => Operador::Distinto,
                    BinaryOperator::Lt => Operador::Menor,
                    BinaryOperator::LtEq => Operador::MenorIgual,
                    BinaryOperator::Gt => Operador::Mayor,
                    BinaryOperator::GtEq => Operador::MayorIgual,
                    _ => return libre(),
                };
                match self.valor(right) {
                    Some(v) if !matches!(v, ValorFiltro::Ninguno) => simple(left, operador, v),
                    _ => libre(),
                }
            }
            Expr::IsNull(x) => simple(x, Operador::EsNulo, ValorFiltro::Ninguno),
            Expr::IsNotNull(x) => simple(x, Operador::NoEsNulo, ValorFiltro::Ninguno),
            Expr::Like { negated: false, any: false, expr, pattern, escape_char } => {
                let escape = match escape_char.as_deref() {
                    None => None,
                    Some(Expr::Value(v)) => match &v.value {
                        Value::SingleQuotedString(s) | Value::NationalStringLiteral(s) => Some(s.clone()),
                        _ => return libre(),
                    },
                    Some(_) => return libre(),
                };
                let escape_ok = escape.as_deref().is_none_or(|x| x == "\\");
                if let Some(ValorFiltro::Texto(p)) = self.valor(pattern) {
                    if escape_ok && let Some((op, t)) = forma_like(&p, escape.is_some()) {
                        return simple(expr, op, ValorFiltro::Texto(t));
                    }
                    if escape.is_none() {
                        return simple(expr, Operador::Como, ValorFiltro::Texto(p));
                    }
                    return libre();
                }
                if escape.is_none()
                    && let Some(partes) = partes_concat(pattern)
                {
                    let es_pct = |x: &Expr| matches!(x, Expr::Value(v) if matches!(&v.value, Value::SingleQuotedString(s) if s == "%"));
                    let (op, medio) = match partes.as_slice() {
                        [a, m, b] if es_pct(a) && es_pct(b) => (Operador::Contiene, *m),
                        [m, b] if es_pct(b) => (Operador::EmpiezaPor, *m),
                        [a, m] if es_pct(a) => (Operador::TerminaEn, *m),
                        _ => return libre(),
                    };
                    if let Some(v) = self.valor(medio)
                        && !matches!(v, ValorFiltro::Texto(_) | ValorFiltro::Ninguno)
                    {
                        return simple(expr, op, v);
                    }
                }
                libre()
            }
            Expr::InList { expr, list, negated } => {
                let mut v = Vec::new();
                for x in list {
                    match literal(x) {
                        Some(s) => v.push(s),
                        None => return libre(),
                    }
                }
                simple(expr, if *negated { Operador::NoEn } else { Operador::En }, ValorFiltro::Lista(v))
            }
            Expr::Between { expr, negated: false, low, high } => match (literal(low), literal(high)) {
                (Some(a), Some(b)) => simple(expr, Operador::Entre, ValorFiltro::Rango(a, b)),
                _ => libre(),
            },
            _ => libre(),
        }
    }

    /// Valor de la derecha de una comparación.
    fn valor(&self, e: &Expr) -> Option<ValorFiltro> {
        Some(match e {
            Expr::Value(v) => match &v.value {
                Value::SingleQuotedString(s) | Value::NationalStringLiteral(s) => ValorFiltro::Texto(s.clone()),
                Value::DoubleQuotedString(s) if matches!(self.d, Dialecto::MySql | Dialecto::MariaDb) => ValorFiltro::Texto(s.clone()),
                Value::Number(n, _) => ValorFiltro::Numero(n.clone()),
                Value::Boolean(b) => ValorFiltro::Booleano(*b),
                Value::Placeholder(p) if p.starts_with(':') && p.len() > 1 => ValorFiltro::Parametro(p[1..].to_string()),
                Value::Null => ValorFiltro::Ninguno,
                _ => ValorFiltro::Libre(e.to_string()),
            },
            Expr::UnaryOp { op: UnaryOperator::Minus, expr } => match expr.as_ref() {
                Expr::Value(v) => match &v.value {
                    Value::Number(n, _) => ValorFiltro::Numero(format!("-{n}")),
                    _ => ValorFiltro::Libre(e.to_string()),
                },
                _ => ValorFiltro::Libre(e.to_string()),
            },
            otro => match self.columna(otro) {
                Some(rc) if !matches!(otro, Expr::Nested(_)) => ValorFiltro::Columna(rc),
                _ => ValorFiltro::Libre(otro.to_string()),
            },
        })
    }
}

/// Partes de una concatenación (`a || b`, `a + b`, `CONCAT(a, b)`).
fn partes_concat(e: &Expr) -> Option<Vec<&Expr>> {
    match e {
        Expr::BinaryOp { op: BinaryOperator::StringConcat | BinaryOperator::Plus, .. } => {
            let mut v = Vec::new();
            fn recoger<'e>(e: &'e Expr, v: &mut Vec<&'e Expr>) {
                match e {
                    Expr::BinaryOp { left, op: BinaryOperator::StringConcat | BinaryOperator::Plus, right } => {
                        recoger(left, v);
                        recoger(right, v);
                    }
                    otro => v.push(otro),
                }
            }
            recoger(e, &mut v);
            Some(v)
        }
        Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("CONCAT") => match &f.args {
            FunctionArguments::List(l) => l
                .args
                .iter()
                .map(|a| match a {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => Some(x),
                    _ => None,
                })
                .collect(),
            _ => None,
        },
        _ => None,
    }
}

/// Forma de un patrón LIKE: `%texto%`, `texto%` o `%texto` sin otros
/// comodines (escapados con `\` si `con_escape`).
fn forma_like(p: &str, con_escape: bool) -> Option<(Operador, String)> {
    // Separa el patrón en caracteres, marcando los comodines reales.
    let mut v: Vec<(char, bool)> = Vec::new();
    let mut it = p.chars();
    while let Some(c) = it.next() {
        if con_escape && c == '\\' {
            v.push((it.next()?, false));
        } else {
            v.push((c, c == '%' || c == '_'));
        }
    }
    let empieza = v.first().is_some_and(|x| x == &('%', true));
    let acaba = v.len() >= 2 && v.last().is_some_and(|x| x == &('%', true));
    let ini = usize::from(empieza);
    let fin = v.len() - usize::from(acaba);
    if ini >= fin && !(empieza && acaba) {
        return None;
    }
    let medio = &v[ini..fin.max(ini)];
    if medio.iter().any(|(_, comodin)| *comodin) || medio.is_empty() {
        return None;
    }
    let texto: String = medio.iter().map(|(c, _)| *c).collect();
    let op = match (empieza, acaba) {
        (true, true) => Operador::Contiene,
        (false, true) => Operador::EmpiezaPor,
        (true, false) => Operador::TerminaEn,
        (false, false) => return None,
    };
    Some((op, texto))
}

/// Literal como texto (para listas y rangos).
fn literal(e: &Expr) -> Option<String> {
    match e {
        Expr::Value(v) => match &v.value {
            Value::SingleQuotedString(s) | Value::NationalStringLiteral(s) | Value::DoubleQuotedString(s) => Some(s.clone()),
            Value::Number(n, _) => Some(n.clone()),
            _ => None,
        },
        Expr::UnaryOp { op: UnaryOperator::Minus, expr } => literal(expr).filter(|n| es_numero(n)).map(|n| format!("-{n}")),
        _ => None,
    }
}

fn numero_entero(e: &Expr) -> Option<u64> {
    match e {
        Expr::Value(v) => match &v.value {
            Value::Number(n, _) => n.parse().ok(),
            _ => None,
        },
        Expr::Nested(x) => numero_entero(x),
        _ => None,
    }
}

/// LIMIT n; los «sin límite» de SQLite (-1) y MySQL (2^64-1) son `None`.
fn limite_de(e: &Expr) -> Result<Option<u64>> {
    if let Expr::UnaryOp { op: UnaryOperator::Minus, .. } = e {
        return Ok(None);
    }
    if let Expr::Value(v) = e
        && let Value::Number(n, _) = &v.value
        && n.len() >= 19
    {
        return Ok(None);
    }
    match numero_entero(e) {
        Some(n) => Ok(Some(n)),
        None => no_rep("LIMIT con una expresión"),
    }
}

fn aplanar<'e>(e: &'e Expr, op: &BinaryOperator, v: &mut Vec<&'e Expr>) {
    match e {
        Expr::BinaryOp { left, op: o, right } if o == op => {
            aplanar(left, op, v);
            aplanar(right, op, v);
        }
        otro => v.push(otro),
    }
}

fn conjunciones_de(e: &Expr) -> Vec<&Expr> {
    let mut v = Vec::new();
    let e = match e {
        Expr::Nested(x) => x.as_ref(),
        otro => otro,
    };
    aplanar(e, &BinaryOperator::And, &mut v);
    v.into_iter().map(|x| if let Expr::Nested(y) = x { y.as_ref() } else { x }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogo::ejemplo;
    use crate::lexico::pruebas::Azar;

    fn col(nodo: IdNodo, c: &str) -> Expresion {
        Expresion::Columna(RefColumna { nodo, columna: c.into() })
    }

    fn salida(e: Expresion, a: Option<Agregado>, alias: Option<&str>) -> ColumnaSalida {
        ColumnaSalida { expresion: e, agregado: a, alias: alias.map(str::to_string), visible: true }
    }

    fn cond(e: Expresion, operador: Operador, valor: ValorFiltro) -> ElementoFiltro {
        ElementoFiltro::Condicion(Condicion { izquierda: e, agregado: None, operador, valor, desactivada: false })
    }

    /// Modelo: clientes c JOIN pedidos p, país y número de pedidos.
    fn modelo_tienda() -> ModeloConsulta {
        let cat = ejemplo::tienda();
        let mut m = ModeloConsulta { agrupacion_automatica: true, ..Default::default() };
        let c = m.anadir_tabla(&cat, RefTabla::new(Some("public"), "clientes"), 0.0, 0.0);
        let p = m.anadir_tabla(&cat, RefTabla::new(Some("public"), "pedidos"), 300.0, 0.0);
        m.columnas.push(salida(col(c, "pais"), None, None));
        m.columnas.push(salida(Expresion::Todas(None), Some(Agregado::Contar), Some("pedidos")));
        m.filtro.elementos.push(cond(col(p, "total"), Operador::Mayor, ValorFiltro::Numero("100".into())));
        m.orden.push(Orden { expresion: Expresion::Todas(None), agregado: Some(Agregado::Contar), descendente: true, nulos_primero: None });
        m.limite = Some(10);
        m
    }

    #[test]
    fn anade_tablas_y_une_por_clave_foranea() {
        let m = modelo_tienda();
        assert_eq!(m.tablas[0].alias, "c");
        assert_eq!(m.tablas[1].alias, "p");
        assert_eq!(m.uniones.len(), 1);
        let u = &m.uniones[0];
        assert_eq!((u.izquierda, u.derecha), (1, 2));
        assert_eq!(u.parejas, vec![("id".to_string(), "cliente_id".to_string())]);
        assert!(u.de_foranea);
        assert!(m.problemas().is_empty(), "{:?}", m.problemas());
    }

    #[test]
    fn genera_sql_por_dialecto() {
        let m = modelo_tienda();
        let pg = generar_sql(&m, Dialecto::Postgres).unwrap();
        assert_eq!(
            pg,
            "SELECT c.pais, COUNT(*) AS pedidos\nFROM public.clientes c\n  JOIN public.pedidos p ON c.id = p.cliente_id\n\
             WHERE p.total > 100\nGROUP BY c.pais\nORDER BY COUNT(*) DESC\nLIMIT 10"
        );
        let ms = generar_sql(&m, Dialecto::SqlServer).unwrap();
        assert!(ms.starts_with("SELECT TOP (10) c.pais, COUNT(*) AS pedidos\n"), "{ms}");
        assert!(!ms.contains("LIMIT"));
        let mut m2 = m.clone();
        m2.desplazamiento = Some(20);
        let ms = generar_sql(&m2, Dialecto::SqlServer).unwrap();
        assert!(ms.ends_with("ORDER BY COUNT(*) DESC\nOFFSET 20 ROWS FETCH NEXT 10 ROWS ONLY"), "{ms}");
        m2.orden.clear();
        let ms = generar_sql(&m2, Dialecto::SqlServer).unwrap();
        assert!(ms.ends_with("ORDER BY (SELECT NULL)\nOFFSET 20 ROWS FETCH NEXT 10 ROWS ONLY"), "{ms}");
        assert!(generar_sql(&m2, Dialecto::MySql).unwrap().ends_with("LIMIT 10 OFFSET 20"));
        m2.limite = None;
        assert!(generar_sql(&m2, Dialecto::Sqlite).unwrap().ends_with("LIMIT -1 OFFSET 20"));
        assert!(generar_sql(&m2, Dialecto::Postgres).unwrap().ends_with("\nOFFSET 20"));
        assert!(generar_sql(&m2, Dialecto::MariaDb).unwrap().ends_with("LIMIT 18446744073709551615 OFFSET 20"));
        // Todo el SQL generado lo entiende el analizador de su dialecto.
        for d in Dialecto::TODOS {
            let s = generar_sql(&m, d).unwrap();
            assert!(Parser::parse_sql(d.analizador().as_ref(), &s).is_ok(), "{d}: {s}");
        }
    }

    #[test]
    fn citado_booleanos_fechas_y_like() {
        let mut m = ModeloConsulta { agrupacion_automatica: true, ..Default::default() };
        m.tablas.push(NodoTabla { id: 1, tabla: RefTabla::new(None, "Ventas 2026"), alias: "v".into(), x: 0.0, y: 0.0, plegada: false, subconsulta: None });
        m.columnas.push(salida(col(1, "Año"), None, Some("año")));
        m.columnas.push(salida(col(1, "order"), None, None));
        m.filtro.elementos.push(cond(col(1, "activo"), Operador::Igual, ValorFiltro::Booleano(true)));
        m.filtro.elementos.push(cond(col(1, "fecha"), Operador::MayorIgual, ValorFiltro::Texto("2026-01-31".into())));
        m.filtro.elementos.push(cond(col(1, "nombre"), Operador::Contiene, ValorFiltro::Texto("50%_O'k".into())));
        let pg = generar_sql(&m, Dialecto::Postgres).unwrap();
        assert!(pg.contains("SELECT \"Año\" AS \"año\", \"order\"\nFROM \"Ventas 2026\""), "{pg}");
        assert!(pg.contains("activo = TRUE"), "{pg}");
        assert!(pg.contains("fecha >= '2026-01-31'"), "{pg}");
        assert!(pg.contains("nombre LIKE '%50\\%\\_O''k%' ESCAPE '\\'"), "{pg}");
        let my = generar_sql(&m, Dialecto::MySql).unwrap();
        assert!(my.contains("FROM `Ventas 2026`") && my.contains("`order`"), "{my}");
        assert!(my.contains("LIKE '%50\\\\%\\\\_O''k%' ESCAPE '\\\\'"), "{my}");
        let ms = generar_sql(&m, Dialecto::SqlServer).unwrap();
        assert!(ms.contains("FROM [Ventas 2026]") && ms.contains("activo = 1") && ms.contains("fecha >= '20260131'"), "{ms}");
        assert!(ms.contains("N'año'") || ms.contains("[año]"), "{ms}");
        let sq = generar_sql(&m, Dialecto::Sqlite).unwrap();
        assert!(sq.contains("activo = 1"), "{sq}");
        for d in Dialecto::TODOS {
            let s = generar_sql(&m, d).unwrap();
            assert!(Parser::parse_sql(d.analizador().as_ref(), &s).is_ok(), "{d}: {s}");
        }
        // Fecha y hora en SQL Server.
        m.filtro.elementos = vec![cond(col(1, "f"), Operador::Menor, ValorFiltro::Texto("2026-01-31 10:30:00".into()))];
        assert!(generar_sql(&m, Dialecto::SqlServer).unwrap().contains("'2026-01-31T10:30:00'"));
    }

    #[test]
    fn operadores_y_grupos() {
        let mut m = ModeloConsulta { agrupacion_automatica: true, ..Default::default() };
        m.tablas.push(NodoTabla { id: 1, tabla: RefTabla::new(None, "t"), alias: "t".into(), x: 0.0, y: 0.0, plegada: false, subconsulta: None });
        m.filtro = GrupoCondiciones {
            conector: Conector::Y,
            negado: false,
            elementos: vec![
                cond(col(1, "a"), Operador::En, ValorFiltro::Lista(vec!["1".into(), "02".into(), "x".into()])),
                cond(col(1, "b"), Operador::Entre, ValorFiltro::Rango("1".into(), "9".into())),
                ElementoFiltro::Grupo(GrupoCondiciones {
                    conector: Conector::O,
                    negado: true,
                    elementos: vec![
                        cond(col(1, "c"), Operador::EsNulo, ValorFiltro::Ninguno),
                        cond(col(1, "d"), Operador::EmpiezaPor, ValorFiltro::Parametro("pref".into())),
                    ],
                }),
                cond(Expresion::Libre("EXISTS (SELECT 1)".into()), Operador::Igual, ValorFiltro::Ninguno),
                ElementoFiltro::Condicion(Condicion {
                    izquierda: col(1, "e"),
                    agregado: None,
                    operador: Operador::Igual,
                    valor: ValorFiltro::Numero("1".into()),
                    desactivada: true,
                }),
            ],
        };
        let s = generar_sql(&m, Dialecto::Postgres).unwrap();
        assert_eq!(
            s,
            "SELECT *\nFROM t\nWHERE a IN (1, '02', 'x')\n  AND b BETWEEN 1 AND 9\n  AND NOT (c IS NULL OR d LIKE :pref || '%')\n  AND EXISTS (SELECT 1)"
        );
        let my = generar_sql(&m, Dialecto::MySql).unwrap();
        assert!(my.contains("d LIKE CONCAT(:pref, '%')"), "{my}");
        let ms = generar_sql(&m, Dialecto::SqlServer).unwrap();
        assert!(ms.contains("d LIKE :pref + '%'"), "{ms}");
        // Errores claros.
        m.filtro.elementos = vec![cond(col(1, "a"), Operador::En, ValorFiltro::Lista(vec![]))];
        assert!(matches!(generar_sql(&m, Dialecto::Postgres), Err(Error::Invalido(_))));
        m.filtro.elementos = vec![cond(col(1, "a"), Operador::Igual, ValorFiltro::Numero("1; DROP".into()))];
        assert!(matches!(generar_sql(&m, Dialecto::Postgres), Err(Error::Invalido(_))));
        m.filtro.elementos = vec![cond(col(1, "a"), Operador::Igual, ValorFiltro::Parametro("a b".into()))];
        assert!(matches!(generar_sql(&m, Dialecto::Postgres), Err(Error::Invalido(_))));
    }

    #[test]
    fn uniones_por_dialecto() {
        let mut m = modelo_tienda();
        m.columnas.clear();
        m.filtro.elementos.clear();
        m.orden.clear();
        m.limite = None;
        m.columnas.push(salida(col(1, "nombre"), None, None));
        m.uniones[0].tipo = TipoUnion::Completa;
        assert!(matches!(generar_sql(&m, Dialecto::MySql), Err(Error::NoSoportado { .. })));
        assert!(generar_sql(&m, Dialecto::Postgres).unwrap().contains("FULL JOIN"));
        m.uniones[0].tipo = TipoUnion::Derecha;
        assert!(generar_sql(&m, Dialecto::Postgres).unwrap().contains("RIGHT JOIN public.pedidos p"));
        // SQLite: se escribe como LEFT JOIN empezando por la otra tabla.
        let sq = generar_sql(&m, Dialecto::Sqlite).unwrap();
        assert!(sq.contains("FROM public.pedidos p\n  LEFT JOIN public.clientes c ON c.id = p.cliente_id"), "{sq}");
        m.uniones[0].tipo = TipoUnion::Cruzada;
        assert!(generar_sql(&m, Dialecto::Postgres).unwrap().ends_with("CROSS JOIN public.pedidos p"));
        // Tabla suelta: coma.
        m.uniones.clear();
        assert!(generar_sql(&m, Dialecto::Postgres).unwrap().contains("FROM public.clientes c, public.pedidos p"));
        assert!(!m.problemas().is_empty());
    }

    #[test]
    fn nulos_primero() {
        let mut m = ModeloConsulta { agrupacion_automatica: true, ..Default::default() };
        m.tablas.push(NodoTabla { id: 1, tabla: RefTabla::new(None, "t"), alias: "t".into(), x: 0.0, y: 0.0, plegada: false, subconsulta: None });
        m.orden.push(Orden { expresion: col(1, "a"), agregado: None, descendente: true, nulos_primero: Some(false) });
        assert!(generar_sql(&m, Dialecto::Postgres).unwrap().ends_with("ORDER BY a DESC NULLS LAST"));
        assert!(generar_sql(&m, Dialecto::MySql).unwrap().ends_with("ORDER BY CASE WHEN a IS NULL THEN 1 ELSE 0 END, a DESC"));
    }

    #[test]
    fn quitar_tabla_limpia_todo() {
        let mut m = modelo_tienda();
        m.filtro.elementos.push(ElementoFiltro::Grupo(GrupoCondiciones {
            conector: Conector::O,
            negado: false,
            elementos: vec![cond(col(2, "id"), Operador::Igual, ValorFiltro::Columna(RefColumna { nodo: 1, columna: "id".into() }))],
        }));
        m.quitar_tabla(2);
        assert_eq!(m.tablas.len(), 1);
        assert!(m.uniones.is_empty());
        assert!(m.filtro.elementos.is_empty());
        assert_eq!(m.columnas.len(), 2);
        m.quitar_tabla(1);
        assert!(m.columnas.len() == 1 && matches!(m.columnas[0].expresion, Expresion::Todas(None)));
        assert!(!m.problemas().is_empty());
    }

    #[test]
    fn sugerencias_por_nombre_sin_claves() {
        let mut cat = ejemplo::tienda();
        for t in &mut cat.tablas {
            t.foraneas.clear();
        }
        let mut m = ModeloConsulta::default();
        m.anadir_tabla(&cat, RefTabla::new(Some("public"), "pedidos"), 0.0, 0.0);
        let c = m.anadir_tabla(&cat, RefTabla::new(Some("public"), "clientes"), 0.0, 0.0);
        let u = sugerir_uniones(&cat, &m, c);
        assert!(!u.is_empty());
        assert_eq!(m.uniones[0].parejas, vec![("cliente_id".to_string(), "id".to_string())]);
        assert!(!m.uniones[0].de_foranea);
        assert_eq!(singular("paises"), "pais");
        assert_eq!(singular("clientes"), "cliente");
        assert_eq!(singular("categories"), "category");
    }

    #[test]
    fn desde_sql_basico() {
        let cat = ejemplo::tienda();
        let sql = "SELECT c.pais, count(*) AS n FROM clientes c JOIN pedidos p ON p.cliente_id = c.id \
                   WHERE p.total > 100 AND (c.nombre LIKE 'A%' OR c.pais IN ('ES', 'PT')) GROUP BY c.pais \
                   HAVING count(*) > 5 ORDER BY n DESC LIMIT 10";
        let m = desde_sql(Dialecto::Postgres, sql, Some(&cat)).unwrap();
        assert_eq!(m.tablas.len(), 2);
        assert_eq!(m.tablas[0].tabla, RefTabla::new(Some("public"), "clientes"));
        assert!(m.uniones[0].de_foranea);
        assert_eq!(m.uniones[0].parejas, vec![("id".to_string(), "cliente_id".to_string())]);
        assert_eq!(m.columnas[1].agregado, Some(Agregado::Contar));
        assert!(m.agrupacion_automatica && m.agrupar.is_empty());
        assert_eq!(m.filtro.elementos.len(), 2);
        assert!(matches!(&m.filtro.elementos[1], ElementoFiltro::Grupo(g) if g.conector == Conector::O));
        assert_eq!(m.filtro_grupos.elementos.len(), 1);
        assert_eq!(m.limite, Some(10));
        let ElementoFiltro::Grupo(g) = &m.filtro.elementos[1] else { panic!() };
        let ElementoFiltro::Condicion(c) = &g.elementos[0] else { panic!() };
        assert_eq!((c.operador, &c.valor), (Operador::EmpiezaPor, &ValorFiltro::Texto("A".into())));
        // Lo que no cabe en el modelo.
        for (sql, motivo) in [
            ("SELECT 1 UNION SELECT 2", "UNION"),
            ("WITH x AS (SELECT 1) SELECT * FROM x", "WITH"),
            ("SELECT * FROM (SELECT 1) x", "sin FROM (en la subconsulta x)"),
            ("UPDATE t SET a = 1", "SELECT"),
            ("SELECT * FROM a JOIN b ON a.x > b.y", "igualdad"),
            ("SELECT DISTINCT ON (a) a FROM t", "DISTINCT ON"),
            ("SELECT 1; SELECT 2", "varias"),
        ] {
            match desde_sql(Dialecto::Postgres, sql, None) {
                Err(Error::NoRepresentable(m)) => assert!(m.contains(motivo), "{sql}: {m}"),
                otro => panic!("{sql}: {otro:?}"),
            }
        }
        assert!(matches!(desde_sql(Dialecto::Postgres, "SELEC", None), Err(Error::Sintaxis { .. })));
        // TOP y OFFSET FETCH de SQL Server, LIMIT a, b de MySQL.
        let m = desde_sql(Dialecto::SqlServer, "SELECT TOP (5) * FROM t", None).unwrap();
        assert_eq!(m.limite, Some(5));
        let m = desde_sql(Dialecto::SqlServer, "SELECT * FROM t ORDER BY (SELECT NULL) OFFSET 3 ROWS FETCH NEXT 4 ROWS ONLY", None).unwrap();
        assert_eq!((m.limite, m.desplazamiento, m.orden.len()), (Some(4), Some(3), 0));
        let m = desde_sql(Dialecto::MySql, "SELECT * FROM t LIMIT 3, 5", None).unwrap();
        assert_eq!((m.limite, m.desplazamiento), (Some(5), Some(3)));
    }

    #[test]
    fn modelo_anotado_conserva_posiciones() {
        let mut m = modelo_tienda();
        m.tablas[1].x = 777.0;
        let sql = generar_sql(&m, Dialecto::Postgres).unwrap();
        let anotado = anotar_modelo(&sql, &m);
        assert!(anotado.contains("-- dbcontroler:modelo {"));
        assert_eq!(quitar_anotacion(&anotado), sql);
        assert_eq!(modelo_anotado(&anotado), Some(m.clone()));
        assert_eq!(desde_sql(Dialecto::Postgres, &anotado, None).unwrap(), m);
        // Si el SQL se ha cambiado a mano, manda el SQL.
        let cambiado = anotado.replace("LIMIT 10", "LIMIT 20");
        let m2 = desde_sql(Dialecto::Postgres, &cambiado, Some(&ejemplo::tienda())).unwrap();
        assert_eq!(m2.limite, Some(20));
        // Volver a anotar sustituye el comentario.
        assert_eq!(anotar_modelo(&anotado, &m).matches("dbcontroler:modelo").count(), 1);
    }

    /// Modelo aleatorio que el SQL puede representar sin ambigüedad.
    fn modelo_al_azar(az: &mut Azar, d: Dialecto) -> ModeloConsulta {
        let nombres = ["clientes", "pedidos", "lineas_pedido", "productos", "Año Fiscal", "order"];
        let columnas = ["id", "nombre", "total", "pais", "cliente_id", "Fecha Alta", "select"];
        let mut m = ModeloConsulta { agrupacion_automatica: true, ..Default::default() };
        let n = 1 + az.hasta(4);
        for i in 0..n {
            let nombre = az.elegir(&nombres);
            let esquema = if az.hasta(4) == 0 { Some("ventas") } else { None };
            let existentes: Vec<String> = m.tablas.iter().map(|t| t.alias.clone()).collect();
            let alias = alias_para(nombre, &existentes);
            let id = i as IdNodo + 1;
            m.tablas.push(NodoTabla { id, tabla: RefTabla::new(esquema, nombre), alias, x: 0.0, y: 0.0, plegada: false, subconsulta: None });
            if i > 0 {
                let mut tipos = vec![TipoUnion::Interna, TipoUnion::Izquierda, TipoUnion::Cruzada];
                if d != Dialecto::Sqlite {
                    tipos.push(TipoUnion::Derecha);
                }
                if !matches!(d, Dialecto::MySql | Dialecto::MariaDb) {
                    tipos.push(TipoUnion::Completa);
                }
                let tipo = az.elegir(&tipos);
                // Con la tabla anterior: así el orden del FROM se conserva.
                let izquierda = id - 1;
                let parejas = if tipo == TipoUnion::Cruzada {
                    vec![]
                } else {
                    (0..1 + az.hasta(2)).map(|_| (az.elegir(&columnas).to_string(), az.elegir(&columnas).to_string())).collect()
                };
                m.uniones.push(Union { tipo, izquierda, derecha: id, parejas, de_foranea: false });
            }
        }
        let ids: Vec<IdNodo> = m.tablas.iter().map(|t| t.id).collect();
        let rc = |az: &mut Azar| RefColumna { nodo: az.elegir(&ids), columna: az.elegir(&columnas).to_string() };
        // Columnas.
        let agregados = [Agregado::Contar, Agregado::ContarDistintos, Agregado::Sumar, Agregado::Media, Agregado::Minimo, Agregado::Maximo];
        for _ in 0..az.hasta(4) {
            let agregado = if az.hasta(3) == 0 { Some(az.elegir(&agregados)) } else { None };
            let expresion = if agregado == Some(Agregado::Contar) && az.moneda() { Expresion::Todas(None) } else { Expresion::Columna(rc(az)) };
            let alias = if az.hasta(3) == 0 { Some(format!("col_{}", az.hasta(100))) } else { None };
            let c = ColumnaSalida { expresion, agregado, alias, visible: true };
            if !m.columnas.contains(&c) {
                m.columnas.push(c);
            }
        }
        if az.hasta(5) == 0 && !m.columnas.is_empty() {
            m.columnas.insert(0, ColumnaSalida { expresion: Expresion::Todas(Some(az.elegir(&ids))), agregado: None, alias: None, visible: true });
            if ids.len() == 1 {
                m.columnas.remove(0);
            }
        }
        m.distintas = az.hasta(4) == 0;
        // Filtro.
        m.filtro = grupo_al_azar(az, d, &ids, &columnas, 0);
        // Agrupación explícita (distinta de la automática) a veces.
        let hay_agregados = m.columnas.iter().any(|c| c.agregado.is_some());
        if hay_agregados && az.hasta(3) == 0 {
            let extra = Expresion::Columna(RefColumna { nodo: ids[0], columna: "agrupador".into() });
            m.agrupar = vec![extra];
            m.agrupacion_automatica = false;
            for c in &mut m.columnas {
                if c.agregado.is_none() {
                    c.agregado = Some(Agregado::Maximo);
                    if matches!(c.expresion, Expresion::Todas(_)) {
                        c.expresion = Expresion::Columna(RefColumna { nodo: ids[0], columna: "id".into() });
                    }
                }
            }
        } else if hay_agregados && m.columnas.iter().any(|c| c.agregado.is_none() && matches!(c.expresion, Expresion::Todas(_))) {
            m.columnas.retain(|c| !matches!(c.expresion, Expresion::Todas(_)) || c.agregado.is_some());
        }
        let hay_agregados = m.columnas.iter().any(|c| c.agregado.is_some());
        if hay_agregados && az.moneda() {
            m.filtro_grupos.elementos.push(ElementoFiltro::Condicion(Condicion {
                izquierda: Expresion::Todas(None),
                agregado: Some(Agregado::Contar),
                operador: Operador::Mayor,
                valor: ValorFiltro::Numero("1".into()),
                desactivada: false,
            }));
        }
        // Orden.
        for _ in 0..az.hasta(3) {
            let nulos = if matches!(d, Dialecto::Postgres | Dialecto::Sqlite) && az.hasta(3) == 0 { Some(az.moneda()) } else { None };
            let agregado = if hay_agregados && az.moneda() { Some(Agregado::Sumar) } else { None };
            m.orden.push(Orden { expresion: Expresion::Columna(rc(az)), agregado, descendente: az.moneda(), nulos_primero: nulos });
        }
        if az.moneda() {
            m.limite = Some(1 + az.hasta(1000) as u64);
        }
        if az.hasta(4) == 0 {
            m.desplazamiento = Some(az.hasta(500) as u64);
            if d == Dialecto::SqlServer && m.orden.is_empty() {
                m.orden.push(Orden { expresion: Expresion::Columna(rc(az)), agregado: None, descendente: false, nulos_primero: None });
            }
        }
        m
    }

    fn grupo_al_azar(az: &mut Azar, d: Dialecto, ids: &[IdNodo], columnas: &[&str], nivel: usize) -> GrupoCondiciones {
        let mut g = GrupoCondiciones { conector: if az.moneda() { Conector::Y } else { Conector::O }, negado: nivel > 0 && az.hasta(3) == 0, elementos: vec![] };
        let n = if nivel == 0 { az.hasta(4) } else { 2 + az.hasta(2) };
        let textos = ["ES", "O'Brien", "50%", "a_b", "ñandú", "x\\y", "Juan Pérez"];
        for _ in 0..n {
            if nivel < 2 && az.hasta(5) == 0 {
                g.elementos.push(ElementoFiltro::Grupo(grupo_al_azar(az, d, ids, columnas, nivel + 1)));
                continue;
            }
            let izquierda = Expresion::Columna(RefColumna { nodo: az.elegir(ids), columna: az.elegir(columnas).to_string() });
            let (operador, valor) = match az.hasta(12) {
                0 => (Operador::Igual, ValorFiltro::Texto(az.elegir(&textos).to_string())),
                1 => (Operador::Distinto, ValorFiltro::Numero(az.elegir(&["5", "12.5", "-3", "0"]).to_string())),
                2 => (az.elegir(&[Operador::Menor, Operador::MenorIgual, Operador::Mayor, Operador::MayorIgual]), ValorFiltro::Numero("7".into())),
                3 => (az.elegir(&[Operador::Contiene, Operador::EmpiezaPor, Operador::TerminaEn]), ValorFiltro::Texto(az.elegir(&textos).to_string())),
                4 => (Operador::Contiene, ValorFiltro::Parametro("buscar".into())),
                5 => (az.elegir(&[Operador::En, Operador::NoEn]), ValorFiltro::Lista(vec!["a".into(), "1".into(), "007".into()])),
                6 => (Operador::Entre, ValorFiltro::Rango("1".into(), "9".into())),
                7 => (az.elegir(&[Operador::EsNulo, Operador::NoEsNulo]), ValorFiltro::Ninguno),
                8 if !matches!(d, Dialecto::Sqlite | Dialecto::SqlServer) => (Operador::Igual, ValorFiltro::Booleano(az.moneda())),
                9 => (Operador::Igual, ValorFiltro::Columna(RefColumna { nodo: az.elegir(ids), columna: "id".into() })),
                10 => (Operador::Igual, ValorFiltro::Parametro("p1".into())),
                _ => (Operador::Como, ValorFiltro::Texto("a%b".into())),
            };
            g.elementos.push(ElementoFiltro::Condicion(Condicion { izquierda, agregado: None, operador, valor, desactivada: false }));
        }
        g
    }

    /// Normaliza lo que el SQL no guarda: posiciones y grupos triviales.
    fn normalizar(mut m: ModeloConsulta) -> ModeloConsulta {
        for t in &mut m.tablas {
            t.x = 0.0;
            t.y = 0.0;
            t.plegada = false;
        }
        fn grupo(g: &mut GrupoCondiciones) {
            for e in &mut g.elementos {
                if let ElementoFiltro::Grupo(sub) = e {
                    grupo(sub);
                }
            }
            // Un subgrupo de un solo elemento sin negar es ese elemento.
            for e in &mut g.elementos {
                if let ElementoFiltro::Grupo(sub) = e
                    && sub.elementos.len() == 1
                    && !sub.negado
                {
                    *e = sub.elementos.remove(0);
                }
            }
            g.elementos.retain(|e| !matches!(e, ElementoFiltro::Grupo(s) if s.elementos.is_empty() && !s.negado));
            if g.elementos.len() <= 1 && !g.negado {
                g.conector = Conector::Y;
            }
        }
        grupo(&mut m.filtro);
        grupo(&mut m.filtro_grupos);
        for g in [&mut m.filtro, &mut m.filtro_grupos] {
            while g.elementos.len() == 1 && !g.negado && matches!(&g.elementos[0], ElementoFiltro::Grupo(_)) {
                let ElementoFiltro::Grupo(sub) = g.elementos.remove(0) else { unreachable!() };
                *g = sub;
                grupo(g);
            }
        }
        m
    }

    #[test]
    fn propiedad_ida_y_vuelta() {
        let mut az = Azar::new(2026);
        for d in Dialecto::TODOS {
            for i in 0..400 {
                let m = modelo_al_azar(&mut az, d);
                let sql = match generar_sql(&m, d) {
                    Ok(s) => s,
                    Err(e) => panic!("{d} #{i}: {e}\n{m:#?}"),
                };
                let vuelta = desde_sql(d, &sql, None).unwrap_or_else(|e| panic!("{d} #{i}: {e}\n{sql}"));
                assert_eq!(normalizar(vuelta), normalizar(m.clone()), "{d} #{i}:\n{sql}");
                // Y el SQL vuelve a salir igual.
                assert_eq!(generar_sql(&desde_sql(d, &sql, None).unwrap(), d).unwrap(), sql, "{d} #{i}");
            }
        }
    }
}
