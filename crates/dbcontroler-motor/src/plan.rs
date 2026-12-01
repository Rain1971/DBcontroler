//! Plan de ejecución (EXPLAIN) normalizado a un árbol común.
//!
//! | Motor | Origen |
//! |---|---|
//! | PostgreSQL | `EXPLAIN (FORMAT JSON[, ANALYZE, BUFFERS])` |
//! | MySQL 8 / MariaDB | `EXPLAIN FORMAT=JSON` (`ANALYZE FORMAT=JSON` en MariaDB, `EXPLAIN ANALYZE` en MySQL ≥ 8.0.18 da texto en árbol) |
//! | SQLite | `EXPLAIN QUERY PLAN` (id, padre, detalle) |
//! | SQL Server | `SET SHOWPLAN_XML ON` / `SET STATISTICS XML ON` |
//!
//! La interfaz lo pinta como un árbol de tarjetas con una barra de coste
//! relativo y marca en rojo los nodos con [`NodoPlan::avisos`].

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// Clase normalizada de operación (decide el icono y el color).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClaseOperacion {
    /// Lectura completa de la tabla.
    EscaneoCompleto,
    /// Recorrido de un índice (rango o completo).
    EscaneoIndice,
    /// Búsqueda puntual por índice.
    BusquedaIndice,
    /// Solo el índice, sin ir a la tabla.
    SoloIndice,
    UnionAnidada,
    UnionHash,
    UnionMezcla,
    Ordenacion,
    Agregado,
    Filtro,
    Limite,
    Subconsulta,
    Materializacion,
    UnionConjuntos,
    Modificacion,
    Otra,
}

/// Nodo del plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodoPlan {
    pub clase: ClaseOperacion,
    /// Nombre en español: «Escaneo completo», «Unión hash»…
    pub operacion: String,
    /// Nombre original del motor (`Seq Scan`, `ALL`, `SCAN`, `Clustered
    /// Index Scan`).
    pub operacion_original: String,
    pub objeto: Option<String>,
    pub indice: Option<String>,
    /// Condición de filtro o de unión.
    pub condicion: Option<String>,
    pub coste_inicio: Option<f64>,
    pub coste_total: Option<f64>,
    pub filas_estimadas: Option<f64>,
    /// Con ANALYZE.
    pub filas_reales: Option<f64>,
    pub bucles: Option<u64>,
    pub tiempo_ms: Option<f64>,
    /// Resto de propiedades, tal cual.
    pub detalles: Vec<(String, String)>,
    /// Avisos en español: «lee toda la tabla (2,5 M filas)», «la
    /// estimación se equivoca ×100», «ordenación en disco».
    pub avisos: Vec<String>,
    pub hijos: Vec<NodoPlan>,
}

/// Plan completo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub raiz: NodoPlan,
    /// Se ejecutó de verdad (ANALYZE).
    pub analizado: bool,
    pub tiempo_planificacion_ms: Option<f64>,
    pub tiempo_ejecucion_ms: Option<f64>,
    /// Salida original del servidor (JSON, XML o texto) para «Ver original».
    pub original: String,
}

impl Plan {
    /// Coste total de la raíz (o la suma de tiempos si no hay coste).
    pub fn coste_total(&self) -> Option<f64> {
        self.raiz.coste_total.or(self.raiz.tiempo_ms)
    }
}

impl ClaseOperacion {
    /// Nombre en español.
    pub fn nombre(self) -> &'static str {
        match self {
            ClaseOperacion::EscaneoCompleto => "Escaneo completo",
            ClaseOperacion::EscaneoIndice => "Recorrido de índice",
            ClaseOperacion::BusquedaIndice => "Búsqueda por índice",
            ClaseOperacion::SoloIndice => "Solo índice",
            ClaseOperacion::UnionAnidada => "Bucle anidado",
            ClaseOperacion::UnionHash => "Unión hash",
            ClaseOperacion::UnionMezcla => "Unión por mezcla",
            ClaseOperacion::Ordenacion => "Ordenación",
            ClaseOperacion::Agregado => "Agregado",
            ClaseOperacion::Filtro => "Filtro",
            ClaseOperacion::Limite => "Límite",
            ClaseOperacion::Subconsulta => "Subconsulta",
            ClaseOperacion::Materializacion => "Materialización",
            ClaseOperacion::UnionConjuntos => "Unión de conjuntos",
            ClaseOperacion::Modificacion => "Modificación",
            ClaseOperacion::Otra => "Operación",
        }
    }
}

impl NodoPlan {
    /// Nodo vacío de una clase.
    pub fn nuevo(clase: ClaseOperacion, original: &str) -> Self {
        NodoPlan {
            clase,
            operacion: clase.nombre().into(),
            operacion_original: original.into(),
            objeto: None,
            indice: None,
            condicion: None,
            coste_inicio: None,
            coste_total: None,
            filas_estimadas: None,
            filas_reales: None,
            bucles: None,
            tiempo_ms: None,
            detalles: Vec::new(),
            avisos: Vec::new(),
            hijos: Vec::new(),
        }
    }

    /// Recorre el árbol en profundidad.
    pub fn recorrer<'a>(&'a self, f: &mut impl FnMut(&'a NodoPlan)) {
        f(self);
        for h in &self.hijos {
            h.recorrer(f);
        }
    }

    /// Filas que produce (reales por bucle × bucles, o estimadas).
    fn filas(&self) -> Option<f64> {
        self.filas_reales.map(|r| r * self.bucles.unwrap_or(1).max(1) as f64).or(self.filas_estimadas)
    }
}

/// Filas a partir de las que un escaneo completo merece un aviso.
const FILAS_GRANDES: f64 = 100_000.0;

/// Formato corto de un número de filas: «2,5 M», «12 mil».
fn cantidad(n: f64) -> String {
    if n >= 1_000_000.0 {
        format!("{:.1} M", n / 1_000_000.0).replace('.', ",")
    } else if n >= 10_000.0 {
        format!("{:.0} mil", n / 1000.0)
    } else {
        format!("{n:.0}")
    }
}

/// Añade los avisos automáticos a todo el árbol.
fn poner_avisos(n: &mut NodoPlan) {
    for h in &mut n.hijos {
        poner_avisos(h);
    }
    if n.clase == ClaseOperacion::EscaneoCompleto
        && let Some(f) = n.filas_reales.or(n.filas_estimadas)
        && f >= FILAS_GRANDES
    {
        n.avisos.push(format!("lee toda la tabla ({} filas): quizá falte un índice", cantidad(f)));
    }
    if let (Some(e), Some(r)) = (n.filas_estimadas, n.filas_reales) {
        let (a, b) = (e.max(1.0), r.max(1.0));
        let factor = if a > b { a / b } else { b / a };
        if factor >= 10.0 && (e - r).abs() >= 100.0 {
            n.avisos.push(format!("la estimación se equivoca ×{factor:.0} (estimadas {}, reales {})", cantidad(e), cantidad(r)));
        }
    }
    let en_disco = n.detalles.iter().any(|(k, v)| {
        let k = k.to_ascii_lowercase();
        let v = v.to_ascii_lowercase();
        (k.contains("sort space type") && v == "disk")
            || (k.contains("sort method") && v.contains("external"))
            || k.contains("spilltotempdb")
            || (k.contains("hash batches") && v.parse::<u64>().unwrap_or(1) > 1)
    });
    if en_disco {
        let que = if n.clase == ClaseOperacion::Ordenacion { "ordenación" } else { "operación" };
        n.avisos.push(format!("{que} en disco: no cabe en la memoria de trabajo"));
    }
    if n.clase == ClaseOperacion::UnionAnidada
        && let Some(interior) = n.hijos.get(1)
        && let Some(f) = interior.filas()
        && f >= FILAS_GRANDES
    {
        n.avisos.push(format!("bucle anidado con muchas filas internas ({})", cantidad(f)));
    }
}

fn plan(mut raiz: NodoPlan, original: &str) -> Plan {
    poner_avisos(&mut raiz);
    let analizado = {
        let mut a = false;
        raiz.recorrer(&mut |n| a |= n.filas_reales.is_some());
        a
    };
    Plan { raiz, analizado, tiempo_planificacion_ms: None, tiempo_ejecucion_ms: None, original: original.into() }
}

/// Une varios nodos raíz en uno.
fn raiz_de(mut nodos: Vec<NodoPlan>, nombre: &str) -> NodoPlan {
    if nodos.len() == 1 {
        return nodos.pop().expect("un nodo");
    }
    let mut r = NodoPlan::nuevo(ClaseOperacion::Otra, nombre);
    r.operacion = nombre.into();
    r.coste_total = nodos.iter().filter_map(|n| n.coste_total).reduce(|a, b| a + b);
    r.hijos = nodos;
    r
}

fn json_texto(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(if *b { "sí" } else { "no" }.into()),
        serde_json::Value::Array(a) if a.iter().all(|x| !x.is_object() && !x.is_array()) => {
            Some(a.iter().filter_map(json_texto).collect::<Vec<_>>().join(", "))
        }
        _ => None,
    }
}

fn json_numero(v: Option<&serde_json::Value>) -> Option<f64> {
    match v? {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// `EXPLAIN (FORMAT JSON)` de PostgreSQL.
pub fn desde_postgres_json(json: &str) -> Result<Plan> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| Error::Formato(format!("plan de PostgreSQL: {e}")))?;
    let primero = match &v {
        serde_json::Value::Array(a) => a.first().cloned().unwrap_or_default(),
        otro => otro.clone(),
    };
    let nodo = primero.get("Plan").ok_or_else(|| Error::Formato("plan de PostgreSQL sin «Plan»".into()))?;
    let mut p = plan(nodo_postgres(nodo), json);
    p.tiempo_planificacion_ms = json_numero(primero.get("Planning Time"));
    p.tiempo_ejecucion_ms = json_numero(primero.get("Execution Time"));
    Ok(p)
}

fn nodo_postgres(v: &serde_json::Value) -> NodoPlan {
    let tipo = v.get("Node Type").and_then(|x| x.as_str()).unwrap_or("?");
    let clase = match tipo {
        "Seq Scan" | "Parallel Seq Scan" => ClaseOperacion::EscaneoCompleto,
        "Index Scan" | "Bitmap Heap Scan" | "Bitmap Index Scan" => {
            if v.get("Index Cond").is_some() || v.get("Recheck Cond").is_some() {
                ClaseOperacion::BusquedaIndice
            } else {
                ClaseOperacion::EscaneoIndice
            }
        }
        "Index Only Scan" => ClaseOperacion::SoloIndice,
        "Nested Loop" => ClaseOperacion::UnionAnidada,
        "Hash Join" => ClaseOperacion::UnionHash,
        "Merge Join" => ClaseOperacion::UnionMezcla,
        "Sort" | "Incremental Sort" => ClaseOperacion::Ordenacion,
        "Aggregate" | "HashAggregate" | "GroupAggregate" | "WindowAgg" | "Group" => ClaseOperacion::Agregado,
        "Limit" => ClaseOperacion::Limite,
        "Subquery Scan" | "CTE Scan" | "Function Scan" | "Values Scan" => ClaseOperacion::Subconsulta,
        "Materialize" | "Memoize" | "Hash" => ClaseOperacion::Materializacion,
        "Append" | "Merge Append" | "SetOp" | "Unique" | "Recursive Union" => ClaseOperacion::UnionConjuntos,
        "ModifyTable" => ClaseOperacion::Modificacion,
        _ => ClaseOperacion::Otra,
    };
    let mut n = NodoPlan::nuevo(clase, tipo);
    if clase == ClaseOperacion::Otra {
        n.operacion = tipo.into();
    }
    if let Some(s) = v.get("Strategy").and_then(|x| x.as_str())
        && tipo == "Aggregate"
    {
        n.operacion_original = format!("{tipo} ({s})");
    }
    let tabla = v.get("Relation Name").and_then(|x| x.as_str());
    n.objeto = tabla.map(|t| match v.get("Schema").and_then(|x| x.as_str()) {
        Some(e) => format!("{e}.{t}"),
        None => t.to_string(),
    });
    n.indice = v.get("Index Name").and_then(|x| x.as_str()).map(str::to_string);
    n.condicion = ["Index Cond", "Hash Cond", "Merge Cond", "Join Filter", "Filter", "Recheck Cond"]
        .iter()
        .filter_map(|k| v.get(*k).and_then(|x| x.as_str()))
        .map(str::to_string)
        .reduce(|a, b| format!("{a} AND {b}"));
    n.coste_inicio = json_numero(v.get("Startup Cost"));
    n.coste_total = json_numero(v.get("Total Cost"));
    n.filas_estimadas = json_numero(v.get("Plan Rows"));
    n.filas_reales = json_numero(v.get("Actual Rows"));
    n.bucles = json_numero(v.get("Actual Loops")).map(|x| x as u64);
    n.tiempo_ms = json_numero(v.get("Actual Total Time")).map(|t| t * n.bucles.unwrap_or(1).max(1) as f64);
    if let Some(o) = v.as_object() {
        for (k, x) in o {
            if matches!(
                k.as_str(),
                "Node Type" | "Plans" | "Relation Name" | "Schema" | "Index Name" | "Startup Cost" | "Total Cost" | "Plan Rows"
                    | "Actual Rows" | "Actual Loops" | "Actual Total Time"
            ) {
                continue;
            }
            if let Some(t) = json_texto(x) {
                n.detalles.push((k.clone(), t));
            }
        }
    }
    if let Some(hijos) = v.get("Plans").and_then(|x| x.as_array()) {
        n.hijos = hijos.iter().map(nodo_postgres).collect();
    }
    n
}

/// `EXPLAIN FORMAT=JSON` de MySQL o MariaDB (también `ANALYZE FORMAT=JSON`
/// de MariaDB, con `r_rows` y `r_total_time_ms`).
pub fn desde_mysql_json(json: &str) -> Result<Plan> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| Error::Formato(format!("plan de MySQL: {e}")))?;
    let qb = v.get("query_block").ok_or_else(|| Error::Formato("plan de MySQL sin «query_block»".into()))?;
    let mut hijos = Vec::new();
    mysql_hijos(qb, &mut hijos);
    let mut raiz = raiz_de(hijos, "Consulta");
    if raiz.coste_total.is_none() {
        raiz.coste_total = json_numero(qb.get("cost_info").and_then(|c| c.get("query_cost")));
    }
    let mut p = plan(raiz, json);
    p.tiempo_ejecucion_ms = json_numero(qb.get("r_total_time_ms"));
    Ok(p)
}

/// Busca operaciones dentro de un objeto o una lista del plan de MySQL.
fn mysql_hijos(v: &serde_json::Value, salida: &mut Vec<NodoPlan>) {
    match v {
        serde_json::Value::Array(a) => {
            for x in a {
                mysql_hijos(x, salida);
            }
        }
        serde_json::Value::Object(o) => {
            for (k, x) in o {
                match mysql_nodo(k, x) {
                    Some(n) => salida.push(n),
                    None if x.is_object() || x.is_array() => {
                        if !matches!(k.as_str(), "cost_info" | "used_columns" | "possible_keys" | "used_key_parts" | "key_length" | "ref") {
                            mysql_hijos(x, salida)
                        }
                    }
                    None => {}
                }
            }
        }
        _ => {}
    }
}

fn mysql_nodo(clave: &str, v: &serde_json::Value) -> Option<NodoPlan> {
    let (clase, original) = match clave {
        "table" => {
            let acceso = v.get("access_type").and_then(|x| x.as_str()).unwrap_or("");
            let cubre = v.get("using_index").and_then(|x| x.as_bool()).unwrap_or(false);
            let c = match acceso {
                "ALL" => ClaseOperacion::EscaneoCompleto,
                _ if cubre => ClaseOperacion::SoloIndice,
                "index" | "range" | "index_merge" => ClaseOperacion::EscaneoIndice,
                "" => ClaseOperacion::Otra,
                _ => ClaseOperacion::BusquedaIndice,
            };
            (c, acceso.to_string())
        }
        "nested_loop" => (ClaseOperacion::UnionAnidada, clave.to_string()),
        "ordering_operation" | "filesort" | "read_sorted_file" => (ClaseOperacion::Ordenacion, clave.to_string()),
        "grouping_operation" => (ClaseOperacion::Agregado, clave.to_string()),
        "duplicates_removal" => (ClaseOperacion::UnionConjuntos, clave.to_string()),
        "union_result" => (ClaseOperacion::UnionConjuntos, clave.to_string()),
        "materialized_from_subquery" | "temporary_table" => (ClaseOperacion::Materializacion, clave.to_string()),
        "attached_subqueries" | "subqueries" | "optimized_away_subqueries" => (ClaseOperacion::Subconsulta, clave.to_string()),
        _ => return None,
    };
    let mut n = NodoPlan::nuevo(clase, &original);
    if clave == "table" {
        n.objeto = v.get("table_name").and_then(|x| x.as_str()).map(str::to_string);
        n.indice = v.get("key").and_then(|x| x.as_str()).map(str::to_string);
        n.condicion = v.get("attached_condition").and_then(|x| x.as_str()).map(str::to_string);
        n.filas_estimadas = json_numero(v.get("rows_examined_per_scan")).or_else(|| json_numero(v.get("rows")));
        n.filas_reales = json_numero(v.get("r_rows"));
        n.bucles = json_numero(v.get("r_loops")).map(|x| x as u64);
        n.tiempo_ms = json_numero(v.get("r_total_time_ms"));
        n.coste_total = json_numero(v.get("cost_info").and_then(|c| c.get("prefix_cost"))).or_else(|| json_numero(v.get("cost")));
        if let Some(o) = v.as_object() {
            for (k, x) in o {
                if matches!(k.as_str(), "possible_keys" | "used_key_parts" | "filtered" | "key_length" | "ref" | "using_index" | "r_filtered")
                    && let Some(t) = json_texto(x)
                {
                    n.detalles.push((k.clone(), t));
                }
            }
        }
    } else {
        if v.get("using_filesort").and_then(|x| x.as_bool()) == Some(true) {
            n.detalles.push(("using_filesort".into(), "sí".into()));
        }
        if v.get("using_temporary_table").and_then(|x| x.as_bool()) == Some(true) {
            n.detalles.push(("using_temporary_table".into(), "sí".into()));
        }
        n.coste_total = json_numero(v.get("cost_info").and_then(|c| c.get("query_cost").or_else(|| c.get("sort_cost"))));
        mysql_hijos(v, &mut n.hijos);
    }
    Some(n)
}

/// `EXPLAIN ANALYZE` (o `EXPLAIN FORMAT=TREE`) de MySQL: árbol en texto
/// con `->` y sangría.
pub fn desde_mysql_arbol(texto: &str) -> Result<Plan> {
    // (sangría, nodo); se cuelga cada nodo del último con menos sangría.
    let mut pila: Vec<(usize, NodoPlan)> = Vec::new();
    let mut raices = Vec::new();
    for linea in texto.lines() {
        let Some(pos) = linea.find("-> ") else { continue };
        let sangria = pos;
        let n = mysql_linea(linea[pos + 3..].trim());
        while let Some((s, _)) = pila.last() {
            if *s >= sangria {
                let (_, hecho) = pila.pop().expect("no vacía");
                match pila.last_mut() {
                    Some((_, padre)) => padre.hijos.push(hecho),
                    None => raices.push(hecho),
                }
            } else {
                break;
            }
        }
        pila.push((sangria, n));
    }
    while let Some((_, hecho)) = pila.pop() {
        match pila.last_mut() {
            Some((_, padre)) => padre.hijos.push(hecho),
            None => raices.push(hecho),
        }
    }
    if raices.is_empty() {
        return Err(Error::Formato("plan de MySQL vacío".into()));
    }
    let raiz = raiz_de(raices, "Consulta");
    let mut p = plan(raiz, texto);
    p.tiempo_ejecucion_ms = p.raiz.tiempo_ms;
    Ok(p)
}

fn mysql_linea(l: &str) -> NodoPlan {
    let (op, resto) = match l.find("  (") {
        Some(i) => (&l[..i], &l[i..]),
        None => (l, ""),
    };
    let op = op.trim();
    let minus = op.to_ascii_lowercase();
    let clase = if minus.starts_with("table scan") {
        ClaseOperacion::EscaneoCompleto
    } else if minus.starts_with("covering index") {
        ClaseOperacion::SoloIndice
    } else if minus.starts_with("index scan") || minus.starts_with("index range scan") {
        ClaseOperacion::EscaneoIndice
    } else if minus.contains("index lookup") || minus.starts_with("rows fetched before execution") || minus.starts_with("constant row") {
        ClaseOperacion::BusquedaIndice
    } else if minus.starts_with("nested loop") {
        ClaseOperacion::UnionAnidada
    } else if minus.contains("hash join") {
        ClaseOperacion::UnionHash
    } else if minus.starts_with("sort") {
        ClaseOperacion::Ordenacion
    } else if minus.contains("aggregate") || minus.starts_with("group") {
        ClaseOperacion::Agregado
    } else if minus.starts_with("filter") {
        ClaseOperacion::Filtro
    } else if minus.starts_with("limit") {
        ClaseOperacion::Limite
    } else if minus.starts_with("materialize") || minus.starts_with("temporary table") {
        ClaseOperacion::Materializacion
    } else if minus.starts_with("union") || minus.starts_with("append") {
        ClaseOperacion::UnionConjuntos
    } else if minus.starts_with("select #") {
        ClaseOperacion::Subconsulta
    } else {
        ClaseOperacion::Otra
    };
    let mut n = NodoPlan::nuevo(clase, op);
    if clase == ClaseOperacion::Otra {
        n.operacion = op.to_string();
    }
    // «Table scan on t», «Index lookup on t using idx (a = 1)».
    if let Some(i) = op.find(" on ") {
        let r = &op[i + 4..];
        let fin = r.find([' ', ':']).unwrap_or(r.len());
        n.objeto = Some(r[..fin].to_string());
        if let Some(j) = r.find(" using ") {
            let u = &r[j + 7..];
            let fin = u.find([' ', '(']).unwrap_or(u.len());
            n.indice = Some(u[..fin].to_string());
        }
        if let Some(j) = r.find('(') {
            n.condicion = Some(r[j..].trim().to_string());
        }
    }
    if let Some(i) = op.find(": ") {
        n.condicion = Some(op[i + 2..].to_string());
    }
    let numero = |clave: &str, desde: &str| -> Option<f64> {
        let i = desde.find(clave)? + clave.len();
        let r = &desde[i..];
        let fin = r.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == 'e' || c == '+' || c == '-')).unwrap_or(r.len());
        r[..fin].parse().ok()
    };
    if let Some(i) = resto.find("(cost=").or_else(|| resto.find("(rows=")) {
        let c = &resto[i..resto[i..].find(')').map_or(resto.len(), |j| i + j)];
        n.coste_total = numero("cost=", c);
        n.filas_estimadas = numero("rows=", c);
    }
    if let Some(i) = resto.find("(actual time=") {
        let c = &resto[i..];
        if let Some(j) = c.find("..") {
            n.tiempo_ms = numero("..", &c[j..]);
        }
        n.filas_reales = numero("rows=", c);
        n.bucles = numero("loops=", c).map(|x| x as u64);
        if let (Some(t), Some(b)) = (n.tiempo_ms, n.bucles) {
            n.tiempo_ms = Some(t * b.max(1) as f64);
        }
    }
    n
}

/// `EXPLAIN QUERY PLAN` de SQLite: filas (id, padre, detalle).
pub fn desde_sqlite(filas: &[(i64, i64, String)]) -> Result<Plan> {
    fn construir(filas: &[(i64, i64, String)], padre: i64) -> Vec<NodoPlan> {
        filas.iter().filter(|(_, p, _)| *p == padre).map(|(id, _, d)| {
            let mut n = nodo_sqlite(d);
            n.hijos = construir(filas, *id);
            n
        }).collect()
    }
    let texto: String = filas.iter().map(|(i, p, d)| format!("{i}|{p}|{d}\n")).collect();
    let raices = construir(filas, 0);
    if raices.is_empty() {
        let mut n = NodoPlan::nuevo(ClaseOperacion::Otra, "");
        n.operacion = "Sin operaciones".into();
        return Ok(plan(n, &texto));
    }
    Ok(plan(raiz_de(raices, "Consulta"), &texto))
}

fn nodo_sqlite(d: &str) -> NodoPlan {
    let m = d.to_ascii_uppercase();
    let clase = if m.starts_with("SCAN") && m.contains("COVERING INDEX") {
        ClaseOperacion::SoloIndice
    } else if m.starts_with("SCAN") && m.contains("USING INDEX") {
        ClaseOperacion::EscaneoIndice
    } else if m.starts_with("SCAN CONSTANT ROW") {
        ClaseOperacion::Otra
    } else if m.starts_with("SCAN") {
        ClaseOperacion::EscaneoCompleto
    } else if m.starts_with("SEARCH") {
        if m.contains("COVERING INDEX") { ClaseOperacion::SoloIndice } else { ClaseOperacion::BusquedaIndice }
    } else if m.contains("TEMP B-TREE FOR ORDER BY") || m.contains("TEMP B-TREE FOR RIGHT PART OF ORDER BY") {
        ClaseOperacion::Ordenacion
    } else if m.contains("TEMP B-TREE FOR GROUP BY") || m.contains("TEMP B-TREE FOR DISTINCT") {
        ClaseOperacion::Agregado
    } else if m.contains("SUBQUERY") || m.starts_with("CO-ROUTINE") {
        ClaseOperacion::Subconsulta
    } else if m.starts_with("COMPOUND") || m.starts_with("UNION") || m.starts_with("LEFT-MOST") || m.starts_with("EXCEPT") || m.starts_with("INTERSECT") {
        ClaseOperacion::UnionConjuntos
    } else if m.starts_with("MATERIALIZE") {
        ClaseOperacion::Materializacion
    } else {
        ClaseOperacion::Otra
    };
    let mut n = NodoPlan::nuevo(clase, d);
    if clase == ClaseOperacion::Otra {
        n.operacion = d.to_string();
    }
    let palabras: Vec<&str> = d.split_whitespace().collect();
    if matches!(palabras.first().map(|p| p.to_ascii_uppercase()).as_deref(), Some("SCAN" | "SEARCH")) {
        // «SCAN t», «SCAN TABLE t» (versiones antiguas), «SEARCH t USING …».
        let mut i = 1;
        if palabras.get(1).is_some_and(|p| p.eq_ignore_ascii_case("TABLE")) {
            i = 2;
        }
        n.objeto = palabras.get(i).map(|s| s.to_string());
        if let Some(j) = palabras.iter().position(|p| p.eq_ignore_ascii_case("INDEX")) {
            n.indice = palabras.get(j + 1).map(|s| s.to_string());
        } else if m.contains("PRIMARY KEY") {
            n.indice = Some("PRIMARY KEY".into());
        }
        if let Some(j) = d.find('(') {
            n.condicion = Some(d[j..].to_string());
        }
    }
    n
}

/// Nombre de SQL Server tal como viene en el plan (`[a]]b]`), sin los
/// corchetes y sin el escape.
fn sin_corchetes(t: &str) -> String {
    let t = t.trim();
    match t.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        Some(x) => x.replace("]]", "]"),
        None => t.to_string(),
    }
}

/// `base.esquema.tabla` del plan, cada parte citada si hace falta (un punto
/// dentro de un nombre no se confunde con un separador).
fn nombre_sqlserver(partes: &[Option<String>]) -> String {
    partes
        .iter()
        .flatten()
        .map(|p| dbcontroler_sql::Dialecto::SqlServer.citar_si_hace_falta(&sin_corchetes(p)))
        .collect::<Vec<_>>()
        .join(".")
}

/// Showplan XML de SQL Server (estimado o real).
pub fn desde_sqlserver_xml(xml: &str) -> Result<Plan> {
    use quick_xml::events::Event;
    let mut lector = quick_xml::Reader::from_str(xml);
    // Pila de nodos abiertos: sentencias (StmtSimple) y operaciones (RelOp).
    let mut pila: Vec<(bool, NodoPlan)> = Vec::new();
    let mut raices: Vec<NodoPlan> = Vec::new();
    let mut en_predicado = 0usize;
    let mut tiempo_total: Option<f64> = None;
    loop {
        let ev = lector.read_event().map_err(|e| Error::Formato(format!("plan XML de SQL Server: {e}")))?;
        let (inicio, vacio) = match &ev {
            Event::Start(e) => (Some(e.clone()), false),
            Event::Empty(e) => (Some(e.clone()), true),
            Event::End(e) => {
                let nombre = e.local_name().as_ref().to_vec();
                match nombre.as_slice() {
                    b"RelOp" | b"StmtSimple" => cerrar_nodo_xml(&mut pila, &mut raices),
                    b"Predicate" | b"SeekPredicates" | b"SeekPredicateNew" => en_predicado = en_predicado.saturating_sub(1),
                    _ => {}
                }
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        let Some(e) = inicio else { continue };
        let atributos: Vec<(String, String)> = e
            .attributes()
            .flatten()
            .map(|a| {
                (
                    String::from_utf8_lossy(a.key.local_name().as_ref()).into_owned(),
                    a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|v| v.into_owned()).unwrap_or_default(),
                )
            })
            .collect();
        let at = |k: &str| atributos.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let nombre = e.local_name().as_ref().to_vec();
        match nombre.as_slice() {
            b"StmtSimple" => {
                let mut n = NodoPlan::nuevo(ClaseOperacion::Otra, "Statement");
                n.operacion = at("StatementType").map(|t| format!("Sentencia {t}")).unwrap_or_else(|| "Sentencia".into());
                n.coste_total = at("StatementSubTreeCost").and_then(|x| x.parse().ok());
                n.filas_estimadas = at("StatementEstRows").and_then(|x| x.parse().ok());
                if let Some(t) = at("StatementText") {
                    n.detalles.push(("StatementText".into(), t.trim().to_string()));
                }
                pila.push((false, n));
                if vacio {
                    cerrar_nodo_xml(&mut pila, &mut raices);
                }
            }
            b"RelOp" => {
                let fisica = at("PhysicalOp").unwrap_or_default();
                let logica = at("LogicalOp").unwrap_or_default();
                let mut n = NodoPlan::nuevo(clase_sqlserver(&fisica, &logica), &fisica);
                if n.clase == ClaseOperacion::Otra {
                    n.operacion = fisica.clone();
                }
                n.coste_total = at("EstimatedTotalSubtreeCost").and_then(|x| x.parse().ok());
                n.filas_estimadas = at("EstimateRows").and_then(|x| x.parse().ok());
                if logica != fisica && !logica.is_empty() {
                    n.detalles.push(("LogicalOp".into(), logica));
                }
                for k in ["EstimateIO", "EstimateCPU", "Parallel", "EstimatedExecutionMode"] {
                    if let Some(v) = at(k) {
                        n.detalles.push((k.into(), v));
                    }
                }
                pila.push((true, n));
                if vacio {
                    cerrar_nodo_xml(&mut pila, &mut raices);
                }
            }
            b"Object" => {
                if let Some((true, n)) = pila.last_mut()
                    && n.objeto.is_none()
                {
                    // Base, esquema y tabla: en una consulta entre bases,
                    // CONTABILIDAD.dbo.X y master.dbo.X no se confunden.
                    n.objeto = Some(nombre_sqlserver(&[at("Database"), at("Schema"), at("Table")]));
                    n.indice = at("Index").map(|i| sin_corchetes(&i));
                }
            }
            b"Predicate" | b"SeekPredicates" | b"SeekPredicateNew" if !vacio => en_predicado += 1,
            b"ScalarOperator" if en_predicado > 0 => {
                if let Some((true, n)) = pila.last_mut()
                    && n.condicion.is_none()
                {
                    n.condicion = at("ScalarString");
                }
            }
            b"RunTimeCountersPerThread" => {
                if let Some((true, n)) = pila.last_mut() {
                    let filas: f64 = at("ActualRows").and_then(|x| x.parse().ok()).unwrap_or(0.0);
                    n.filas_reales = Some(n.filas_reales.unwrap_or(0.0) + filas);
                    let ej: u64 = at("ActualExecutions").and_then(|x| x.parse().ok()).unwrap_or(0);
                    n.bucles = Some(n.bucles.unwrap_or(0) + ej);
                    if let Some(t) = at("ActualElapsedms").and_then(|x| x.parse::<f64>().ok()) {
                        n.tiempo_ms = Some(n.tiempo_ms.unwrap_or(0.0).max(t));
                    }
                }
            }
            b"SpillToTempDb" | b"SortSpillDetails" | b"HashSpillDetails" => {
                if let Some((_, n)) = pila.last_mut() {
                    n.detalles.push(("SpillToTempDb".into(), "sí".into()));
                }
            }
            b"MissingIndex" => {
                if let Some((_, n)) = pila.iter_mut().rev().find(|(r, _)| !r) {
                    let t = nombre_sqlserver(&[at("Database"), at("Schema"), at("Table")]);
                    n.avisos.push(format!("SQL Server sugiere un índice en {t}"));
                }
            }
            b"QueryTimeStats" => {
                tiempo_total = at("ElapsedTime").and_then(|x| x.parse().ok());
            }
            _ => {}
        }
    }
    while !pila.is_empty() {
        cerrar_nodo_xml(&mut pila, &mut raices);
    }
    if raices.is_empty() {
        return Err(Error::Formato("plan XML de SQL Server sin operaciones".into()));
    }
    // Una sola sentencia con una sola operación raíz: se muestra la operación.
    let mut raiz = raiz_de(raices, "Lote");
    if raiz.operacion_original == "Statement" && raiz.hijos.len() == 1 && raiz.avisos.is_empty() {
        let coste = raiz.coste_total;
        raiz = raiz.hijos.pop().expect("un hijo");
        raiz.coste_total = raiz.coste_total.or(coste);
    }
    let mut p = plan(raiz, xml);
    p.tiempo_ejecucion_ms = tiempo_total;
    Ok(p)
}

fn cerrar_nodo_xml(pila: &mut Vec<(bool, NodoPlan)>, raices: &mut Vec<NodoPlan>) {
    if let Some((_, n)) = pila.pop() {
        match pila.last_mut() {
            Some((_, padre)) => padre.hijos.push(n),
            None => raices.push(n),
        }
    }
}

fn clase_sqlserver(fisica: &str, logica: &str) -> ClaseOperacion {
    match fisica {
        "Table Scan" | "Clustered Index Scan" => ClaseOperacion::EscaneoCompleto,
        "Index Scan" | "Columnstore Index Scan" => ClaseOperacion::EscaneoIndice,
        "Index Seek" | "Clustered Index Seek" | "Key Lookup" | "RID Lookup" => ClaseOperacion::BusquedaIndice,
        "Nested Loops" => ClaseOperacion::UnionAnidada,
        "Hash Match" if logica.contains("Join") || logica.contains("Semi") => ClaseOperacion::UnionHash,
        "Hash Match" if logica.contains("Aggregate") => ClaseOperacion::Agregado,
        "Hash Match" => ClaseOperacion::UnionConjuntos,
        "Merge Join" => ClaseOperacion::UnionMezcla,
        "Sort" => ClaseOperacion::Ordenacion,
        "Stream Aggregate" | "Window Aggregate" => ClaseOperacion::Agregado,
        "Filter" => ClaseOperacion::Filtro,
        "Top" => ClaseOperacion::Limite,
        "Table Spool" | "Index Spool" | "Row Count Spool" => ClaseOperacion::Materializacion,
        "Concatenation" => ClaseOperacion::UnionConjuntos,
        f if f.contains("Insert") || f.contains("Update") || f.contains("Delete") || f.contains("Merge") => {
            ClaseOperacion::Modificacion
        }
        _ => ClaseOperacion::Otra,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn postgres() {
        let j = r#"[{"Plan": {"Node Type": "Hash Join", "Total Cost": 120.5, "Startup Cost": 1.0, "Plan Rows": 1000,
            "Actual Rows": 10, "Actual Loops": 1, "Actual Total Time": 3.5, "Hash Cond": "(a.id = b.a_id)",
            "Plans": [
              {"Node Type": "Seq Scan", "Relation Name": "pedidos", "Schema": "public", "Plan Rows": 250000, "Total Cost": 100.0,
               "Actual Rows": 250000, "Actual Loops": 1, "Filter": "(total > 10)"},
              {"Node Type": "Sort", "Sort Method": "external merge", "Sort Space Type": "Disk", "Plan Rows": 5}
            ]}, "Planning Time": 0.2, "Execution Time": 4.1}]"#;
        let p = desde_postgres_json(j).unwrap();
        assert!(p.analizado);
        assert_eq!(p.raiz.clase, ClaseOperacion::UnionHash);
        assert_eq!(p.raiz.condicion.as_deref(), Some("(a.id = b.a_id)"));
        assert_eq!(p.tiempo_ejecucion_ms, Some(4.1));
        let scan = &p.raiz.hijos[0];
        assert_eq!(scan.objeto.as_deref(), Some("public.pedidos"));
        assert!(scan.avisos[0].starts_with("lee toda la tabla (250 mil filas)"), "{:?}", scan.avisos);
        assert!(p.raiz.avisos.iter().any(|a| a.contains("×100")), "{:?}", p.raiz.avisos);
        assert!(p.raiz.hijos[1].avisos.iter().any(|a| a.contains("en disco")));
        assert_eq!(p.coste_total(), Some(120.5));
    }

    #[test]
    fn mysql_json_y_arbol() {
        let j = r#"{"query_block": {"select_id": 1, "cost_info": {"query_cost": "12.5"},
            "ordering_operation": {"using_filesort": true, "nested_loop": [
              {"table": {"table_name": "a", "access_type": "ALL", "rows_examined_per_scan": 200000, "cost_info": {"prefix_cost": "10"}}},
              {"table": {"table_name": "b", "access_type": "eq_ref", "key": "PRIMARY", "rows_examined_per_scan": 1}}
            ]}}}"#;
        let p = desde_mysql_json(j).unwrap();
        assert_eq!(p.raiz.clase, ClaseOperacion::Ordenacion);
        let bucle = &p.raiz.hijos[0];
        assert_eq!(bucle.clase, ClaseOperacion::UnionAnidada);
        assert_eq!(bucle.hijos[0].clase, ClaseOperacion::EscaneoCompleto);
        assert!(!bucle.hijos[0].avisos.is_empty());
        assert_eq!(bucle.hijos[1].indice.as_deref(), Some("PRIMARY"));
        let t = "-> Limit: 10 row(s)  (cost=2.5 rows=10) (actual time=0.05..0.06 rows=10 loops=1)\n    -> Filter: (t.a > 5)  (cost=1.25 rows=3) (actual time=0.04..0.05 rows=10 loops=1)\n        -> Table scan on t  (cost=1.25 rows=10) (actual time=0.03..0.04 rows=10 loops=1)\n";
        let p = desde_mysql_arbol(t).unwrap();
        assert_eq!(p.raiz.clase, ClaseOperacion::Limite);
        assert_eq!(p.raiz.hijos[0].clase, ClaseOperacion::Filtro);
        assert_eq!(p.raiz.hijos[0].condicion.as_deref(), Some("(t.a > 5)"));
        let scan = &p.raiz.hijos[0].hijos[0];
        assert_eq!(scan.objeto.as_deref(), Some("t"));
        assert_eq!(scan.filas_reales, Some(10.0));
        assert!(p.analizado);
    }

    #[test]
    fn sqlite() {
        let f = vec![
            (2, 0, "SCAN libros".to_string()),
            (5, 0, "SEARCH autores USING INTEGER PRIMARY KEY (rowid=?)".to_string()),
            (9, 0, "USE TEMP B-TREE FOR ORDER BY".to_string()),
        ];
        let p = desde_sqlite(&f).unwrap();
        assert_eq!(p.raiz.hijos.len(), 3);
        assert_eq!(p.raiz.hijos[0].clase, ClaseOperacion::EscaneoCompleto);
        assert_eq!(p.raiz.hijos[1].clase, ClaseOperacion::BusquedaIndice);
        assert_eq!(p.raiz.hijos[1].condicion.as_deref(), Some("(rowid=?)"));
        assert_eq!(p.raiz.hijos[2].clase, ClaseOperacion::Ordenacion);
        assert!(!p.analizado);
    }

    #[test]
    fn sqlserver() {
        let x = r#"<?xml version="1.0" encoding="utf-16"?>
<ShowPlanXML xmlns="http://schemas.microsoft.com/sqlserver/2004/07/showplan" Version="1.5">
 <BatchSequence><Batch><Statements>
  <StmtSimple StatementText="SELECT * FROM dbo.libros WHERE id = 1" StatementType="SELECT" StatementSubTreeCost="0.0032" StatementEstRows="1">
   <QueryPlan>
    <RelOp NodeId="0" PhysicalOp="Nested Loops" LogicalOp="Inner Join" EstimateRows="1" EstimatedTotalSubtreeCost="0.0032">
     <NestedLoops Optimized="0">
      <RelOp NodeId="1" PhysicalOp="Clustered Index Seek" LogicalOp="Clustered Index Seek" EstimateRows="1" EstimatedTotalSubtreeCost="0.0016">
       <RunTimeInformation><RunTimeCountersPerThread Thread="0" ActualRows="1" ActualExecutions="1" ActualElapsedms="0"/></RunTimeInformation>
       <IndexScan><Object Database="[tienda]" Schema="[dbo]" Table="[libros]" Index="[PK_libros]"/>
        <SeekPredicates><SeekPredicateNew><SeekKeys><Prefix ScanType="EQ"><RangeExpressions><ScalarOperator ScalarString="(1)"/></RangeExpressions></Prefix></SeekKeys></SeekPredicateNew></SeekPredicates>
       </IndexScan>
      </RelOp>
      <RelOp NodeId="2" PhysicalOp="Table Scan" LogicalOp="Table Scan" EstimateRows="300000" EstimatedTotalSubtreeCost="1.5">
       <TableScan><Object Schema="[dbo]" Table="[autores]"/></TableScan>
      </RelOp>
     </NestedLoops>
    </RelOp>
   </QueryPlan>
  </StmtSimple>
 </Statements></Batch></BatchSequence>
</ShowPlanXML>"#;
        let p = desde_sqlserver_xml(x).unwrap();
        assert_eq!(p.raiz.clase, ClaseOperacion::UnionAnidada);
        let seek = &p.raiz.hijos[0];
        assert_eq!(seek.clase, ClaseOperacion::BusquedaIndice);
        // Con la base: en una consulta entre bases no se confunden.
        assert_eq!(seek.objeto.as_deref(), Some("tienda.dbo.libros"));
        assert_eq!(p.raiz.hijos[1].objeto.as_deref(), Some("dbo.autores"));
        assert_eq!(nombre_sqlserver(&[Some("[CONT.2018]".into()), Some("[dbo]".into()), Some("[a]]b]".into())]), "[CONT.2018].dbo.[a]]b]");
        assert_eq!(sin_corchetes("[a]]b]"), "a]b");
        assert_eq!(seek.indice.as_deref(), Some("PK_libros"));
        assert_eq!(seek.condicion.as_deref(), Some("(1)"));
        assert_eq!(seek.filas_reales, Some(1.0));
        assert_eq!(p.raiz.hijos[1].clase, ClaseOperacion::EscaneoCompleto);
        assert!(!p.raiz.hijos[1].avisos.is_empty());
        assert!(p.raiz.avisos.iter().any(|a| a.contains("bucle anidado")));
    }
}
