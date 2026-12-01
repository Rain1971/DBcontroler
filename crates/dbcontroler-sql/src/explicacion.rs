//! Explicación en español de lo que hace una consulta.
//!
//! Se recorre el AST de `sqlparser` y se cuenta en frases cortas, en el
//! orden en que el servidor lo hace lógicamente (FROM → WHERE → GROUP BY →
//! HAVING → SELECT → ORDER BY → LIMIT). Ejemplo:
//!
//! ```text
//! SELECT c.pais, count(*) FROM clientes c JOIN pedidos p ON p.cliente_id = c.id
//! WHERE p.total > 100 GROUP BY c.pais ORDER BY 2 DESC LIMIT 5
//! ```
//!
//! * Toma las filas de **clientes** (c) y las une con **pedidos** (p) cuando
//!   `p.cliente_id = c.id` (solo las que tienen pareja en las dos).
//! * Se queda con las filas en las que `p.total > 100`.
//! * Las agrupa por **país** y cuenta cuántas hay en cada grupo.
//! * Ordena de mayor a menor por el recuento y devuelve las 5 primeras.

use serde::{Deserialize, Serialize};

use sqlparser::ast::{
    Distinct, DuplicateTreatment, Expr, FromTable, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr, Join,
    JoinConstraint, JoinOperator, LimitClause, ObjectName, ObjectType, OrderBy, OrderByKind, OrderBySort, Query, Select,
    SelectItem, SetExpr, SetOperator, SetQuantifier, Spanned, Statement, TableFactor, TopQuantity, UpdateTableFromKind,
};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Span;

use crate::catalogo::TablaCat;
use crate::lexico::{MapaPosiciones, dividir_sentencias};
use crate::validacion::{ClaseSentencia, CodigoDiagnostico, OpcionesValidacion, Severidad, clasificar, validar};
use crate::{Catalogo, Dialecto, Error, Rango, Result};

/// Paso de la explicación, enlazado al fragmento del SQL que lo provoca
/// (la interfaz lo resalta al pasar el ratón).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paso {
    /// Frase en español; puede llevar `**negrita**` para nombres.
    pub texto: String,
    pub rango: Option<Rango>,
}

/// Explicación de una sentencia.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Explicacion {
    /// Una frase: «Cuenta los clientes de cada país con pedidos de más de 100».
    pub resumen: String,
    pub pasos: Vec<Paso>,
    /// Avisos de la validación relevantes para entenderla («ojo: sin WHERE
    /// borra todas las filas»).
    pub advertencias: Vec<String>,
}

/// Explica cada sentencia de `sql`. Con catálogo, usa los comentarios de
/// tablas y columnas y sabe si una unión sigue una clave foránea.
///
/// Si el texto es una sola sentencia que no se puede analizar, devuelve
/// [`crate::Error::Sintaxis`]; en un script con varias, la que no se
/// entiende se explica con una frase genérica y el motivo.
pub fn explicar(dialecto: Dialecto, sql: &str, catalogo: Option<&Catalogo>) -> Result<Vec<Explicacion>> {
    let vacio = Catalogo::vacio(dialecto);
    let cat = catalogo.unwrap_or(&vacio);
    let sentencias = dividir_sentencias(dialecto, sql);
    let una = sentencias.len() == 1;
    let mut r = Vec::new();
    for s in &sentencias {
        let mapa = MapaPosiciones::new(&s.texto);
        let mut advertencias: Vec<String> = validar(cat, &s.texto, &OpcionesValidacion::default())
            .into_iter()
            .filter(|x| x.severidad >= Severidad::Aviso && x.codigo != CodigoDiagnostico::Sintaxis)
            .map(|x| x.mensaje)
            .collect();
        match Parser::parse_sql(dialecto.analizador().as_ref(), &s.texto) {
            Ok(v) => {
                for st in &v {
                    let mut e = Explicador { d: dialecto, cat: catalogo, mapa: &mapa, base: s.rango.start };
                    let mut x = e.sentencia(st);
                    x.advertencias.append(&mut advertencias);
                    x.advertencias.dedup();
                    r.push(x);
                }
            }
            Err(err) => {
                let mensaje = err.to_string().trim_start_matches("sql parser error: ").to_string();
                if una {
                    return Err(Error::Sintaxis { mensaje, posicion: s.posicion, rango: Some(s.rango.clone()) });
                }
                let clase = match clasificar(dialecto, &s.texto) {
                    ClaseSentencia::Lectura => "de consulta",
                    ClaseSentencia::Modificacion => "que modifica datos",
                    ClaseSentencia::Definicion => "que cambia la estructura",
                    ClaseSentencia::Transaccion => "de transacción",
                    ClaseSentencia::Otra => "propia del motor",
                };
                r.push(Explicacion {
                    resumen: format!("Sentencia {clase} que no se puede analizar en detalle"),
                    pasos: vec![Paso { texto: format!("El analizador dice: {mensaje}"), rango: Some(s.rango.clone()) }],
                    advertencias,
                });
            }
        }
    }
    Ok(r)
}

struct Explicador<'a> {
    d: Dialecto,
    cat: Option<&'a Catalogo>,
    mapa: &'a MapaPosiciones<'a>,
    base: usize,
}

/// Texto de una expresión para mostrarlo entre acentos graves.
fn codigo(e: &impl std::fmt::Display) -> String {
    let s = e.to_string();
    let s = if s.chars().count() > 120 { format!("{}…", s.chars().take(117).collect::<String>()) } else { s };
    format!("`{s}`")
}

fn lista_y(v: &[String]) -> String {
    match v.len() {
        0 => String::new(),
        1 => v[0].clone(),
        _ => format!("{} y {}", v[..v.len() - 1].join(", "), v[v.len() - 1]),
    }
}

fn nombre_objeto(o: &ObjectName) -> String {
    o.0.iter().filter_map(|p| p.as_ident()).map(|i| i.value.clone()).collect::<Vec<_>>().join(".")
}

impl Explicador<'_> {
    fn rango(&self, s: Span) -> Option<Rango> {
        self.mapa.rango(s).map(|r| r.start + self.base..r.end + self.base)
    }

    fn union_rangos(&self, a: Option<Rango>, b: Option<Rango>) -> Option<Rango> {
        match (a, b) {
            (Some(x), Some(y)) => Some(x.start.min(y.start)..x.end.max(y.end)),
            (x, y) => x.or(y),
        }
    }

    fn tabla_cat(&self, o: &ObjectName) -> Option<&TablaCat> {
        let p: Vec<&str> = o.0.iter().filter_map(|x| x.as_ident()).map(|i| i.value.as_str()).collect();
        let n = p.last()?;
        let e = if p.len() >= 2 { Some(p[p.len() - 2]) } else { None };
        let b = if p.len() >= 3 { Some(p[p.len() - 3]) } else { None };
        self.cat?.tabla_en(b, e, n)
    }

    /// «**clientes** (c)» con el comentario del catálogo si lo hay.
    fn nombre_origen(&self, f: &TableFactor) -> String {
        match f {
            TableFactor::Table { name, alias, args, .. } => {
                let n = nombre_objeto(name);
                let mut s = if args.is_some() { format!("la función **{n}**") } else { format!("**{n}**") };
                let comentario = self.tabla_cat(name).and_then(|t| t.comentario.clone());
                match (alias, comentario) {
                    (Some(a), Some(c)) => s.push_str(&format!(" ({}, «{c}»)", a.name.value)),
                    (Some(a), None) => s.push_str(&format!(" ({})", a.name.value)),
                    (None, Some(c)) => s.push_str(&format!(" («{c}»)")),
                    (None, None) => {}
                }
                s
            }
            TableFactor::Derived { alias, .. } => match alias {
                Some(a) => format!("una subconsulta ({})", a.name.value),
                None => "una subconsulta".into(),
            },
            TableFactor::NestedJoin { alias, .. } => match alias {
                Some(a) => format!("unas tablas unidas ({})", a.name.value),
                None => "unas tablas unidas".into(),
            },
            otro => format!("**{otro}**"),
        }
    }

    fn nombre_corto(f: &TableFactor) -> String {
        match f {
            TableFactor::Table { name, alias, .. } => {
                alias.as_ref().map(|a| a.name.value.clone()).unwrap_or_else(|| nombre_objeto(name))
            }
            TableFactor::Derived { alias: Some(a), .. } => a.name.value.clone(),
            _ => "la subconsulta".into(),
        }
    }

    fn sentencia(&mut self, st: &Statement) -> Explicacion {
        let rango_todo = self.rango(st.span());
        match st {
            Statement::Query(q) => {
                let (resumen, pasos) = self.consulta(q);
                Explicacion { resumen, pasos, advertencias: Vec::new() }
            }
            Statement::Insert(i) => {
                let tabla = match &i.table {
                    sqlparser::ast::TableObject::TableName(n) => nombre_objeto(n),
                    otro => otro.to_string(),
                };
                let mut pasos = Vec::new();
                let cols: Vec<String> = i.columns.iter().map(|c| c.to_string()).collect();
                let resumen;
                match i.source.as_deref() {
                    Some(Query { body, .. }) if matches!(body.as_ref(), SetExpr::Values(_)) => {
                        let SetExpr::Values(v) = body.as_ref() else { unreachable!() };
                        let n = v.rows.len();
                        resumen = if n == 1 { format!("Inserta una fila en **{tabla}**") } else { format!("Inserta {n} filas en **{tabla}**") };
                        pasos.push(Paso { texto: resumen.clone(), rango: rango_todo.clone() });
                    }
                    Some(q) => {
                        let (r, sub) = self.consulta(q);
                        resumen = format!("Inserta en **{tabla}** el resultado de una consulta");
                        pasos.push(Paso { texto: format!("Calcula las filas: {}", minuscula(&r)), rango: self.rango(q.span()) });
                        pasos.extend(sub.into_iter().map(|p| Paso { texto: format!("· {}", p.texto), rango: p.rango }));
                        pasos.push(Paso { texto: format!("Las inserta en **{tabla}**"), rango: rango_todo.clone() });
                    }
                    None => {
                        resumen = format!("Inserta en **{tabla}**");
                        pasos.push(Paso { texto: resumen.clone(), rango: rango_todo.clone() });
                    }
                }
                if !cols.is_empty() {
                    pasos.push(Paso { texto: format!("Rellena las columnas {}; las demás toman su valor por defecto", lista_y(&cols)), rango: None });
                }
                if let Some(on) = &i.on {
                    let t = on.to_string().to_uppercase();
                    pasos.push(Paso {
                        texto: if t.contains("DO NOTHING") {
                            "Si la fila ya existe (misma clave), no hace nada".into()
                        } else {
                            "Si la fila ya existe (misma clave), la actualiza en lugar de insertarla".into()
                        },
                        rango: None,
                    });
                }
                if i.or.is_some() || i.replace_into {
                    pasos.push(Paso { texto: "Si choca con una fila que ya existe, la sustituye o la ignora según la opción".into(), rango: None });
                }
                if let Some(r) = &i.returning {
                    pasos.push(Paso { texto: format!("Devuelve {} de las filas insertadas", lista_y(&r.iter().map(|x| codigo(x)).collect::<Vec<_>>())), rango: None });
                }
                Explicacion { resumen, pasos, advertencias: Vec::new() }
            }
            Statement::Update(u) => {
                let tabla = Self::nombre_corto(&u.table.relation);
                let cols: Vec<String> = u.assignments.iter().map(|a| a.target.to_string()).collect();
                let mut pasos = vec![Paso { texto: format!("Trabaja sobre {}", self.nombre_origen(&u.table.relation)), rango: self.rango(u.table.relation.span()) }];
                for j in &u.table.joins {
                    pasos.push(self.paso_union(j, &tabla));
                }
                if let Some(UpdateTableFromKind::AfterSet(v) | UpdateTableFromKind::BeforeSet(v)) = &u.from {
                    for twj in v {
                        pasos.push(Paso { texto: format!("Usa también {}", self.nombre_origen(&twj.relation)), rango: self.rango(twj.relation.span()) });
                    }
                }
                let mut advertencias = Vec::new();
                match &u.selection {
                    Some(w) => pasos.push(Paso { texto: format!("Solo en las filas en las que {}", codigo(w)), rango: self.rango(w.span()) }),
                    None => advertencias.push(format!("Sin WHERE: cambia todas las filas de {tabla}")),
                }
                for a in &u.assignments {
                    pasos.push(Paso { texto: format!("Pone {} = {}", codigo(&a.target), codigo(&a.value)), rango: self.rango(a.value.span()) });
                }
                let filtro = if u.selection.is_some() { " de las filas que cumplen el WHERE" } else { " de todas las filas" };
                Explicacion { resumen: format!("Cambia {} en **{tabla}**{filtro}", lista_y(&cols)), pasos, advertencias }
            }
            Statement::Delete(dl) => {
                let tablas = match &dl.from {
                    FromTable::WithFromKeyword(v) | FromTable::WithoutKeyword(v) => v,
                };
                let tabla = if !dl.tables.is_empty() {
                    dl.tables.iter().map(nombre_objeto).collect::<Vec<_>>().join(", ")
                } else {
                    tablas.first().map(|t| Self::nombre_corto(&t.relation)).unwrap_or_default()
                };
                let mut pasos = Vec::new();
                for twj in tablas {
                    pasos.push(Paso { texto: format!("Mira las filas de {}", self.nombre_origen(&twj.relation)), rango: self.rango(twj.relation.span()) });
                    for j in &twj.joins {
                        pasos.push(self.paso_union(j, &tabla));
                    }
                }
                let mut advertencias = Vec::new();
                match &dl.selection {
                    Some(w) => pasos.push(Paso { texto: format!("Borra las que cumplen {}", codigo(w)), rango: self.rango(w.span()) }),
                    None => advertencias.push(format!("Sin WHERE: borra todas las filas de {tabla}")),
                }
                let resumen = if dl.selection.is_some() {
                    format!("Borra de **{tabla}** las filas que cumplen una condición")
                } else {
                    format!("Borra todas las filas de **{tabla}**")
                };
                Explicacion { resumen, pasos, advertencias }
            }
            Statement::Merge(m) => {
                let destino = Self::nombre_corto(&m.table);
                let origen = Self::nombre_corto(&m.source);
                let pasos = vec![
                    Paso { texto: format!("Empareja {} con {} cuando {}", self.nombre_origen(&m.table), self.nombre_origen(&m.source), codigo(&m.on)), rango: self.rango(m.on.span()) },
                    Paso { texto: format!("Aplica {} reglas (WHEN MATCHED / NOT MATCHED): actualiza, inserta o borra según haya pareja", m.clauses.len()), rango: None },
                ];
                Explicacion { resumen: format!("Sincroniza **{destino}** con **{origen}**"), pasos, advertencias: Vec::new() }
            }
            Statement::CreateTable(ct) => {
                let n = nombre_objeto(&ct.name);
                let cols: Vec<String> = ct.columns.iter().map(|c| format!("{} ({})", c.name.value, c.data_type)).collect();
                let mut pasos = Vec::new();
                if !cols.is_empty() {
                    pasos.push(Paso { texto: format!("Columnas: {}", lista_y(&cols)), rango: rango_todo.clone() });
                }
                if let Some(q) = &ct.query {
                    let (r, _) = self.consulta(q);
                    pasos.push(Paso { texto: format!("La rellena con: {}", minuscula(&r)), rango: self.rango(q.span()) });
                }
                Explicacion {
                    resumen: if cols.is_empty() { format!("Crea la tabla **{n}**") } else { format!("Crea la tabla **{n}** con {} columnas", cols.len()) },
                    pasos,
                    advertencias: Vec::new(),
                }
            }
            Statement::CreateView(v) => {
                let (r, pasos) = self.consulta(&v.query);
                Explicacion {
                    resumen: format!("Crea la vista{} **{}**, que guarda esta consulta: {}", if v.materialized { " materializada" } else { "" }, nombre_objeto(&v.name), minuscula(&r)),
                    pasos,
                    advertencias: Vec::new(),
                }
            }
            Statement::CreateIndex(ci) => {
                let cols: Vec<String> = ci.columns.iter().map(|c| c.column.expr.to_string()).collect();
                let n = ci.name.as_ref().map(nombre_objeto).unwrap_or_else(|| "sin nombre".into());
                let unico = if ci.unique { " y no deja repetir valores" } else { "" };
                Explicacion {
                    resumen: format!("Crea el índice **{n}** sobre **{}** ({})", nombre_objeto(&ci.table_name), cols.join(", ")),
                    pasos: vec![Paso { texto: format!("Acelera las búsquedas y ordenaciones por {}{unico}", lista_y(&cols)), rango: rango_todo.clone() }],
                    advertencias: Vec::new(),
                }
            }
            Statement::AlterTable(at) => {
                let ops: Vec<String> = at.operations.iter().map(|o| codigo(o)).collect();
                Explicacion {
                    resumen: format!("Modifica la tabla **{}**", nombre_objeto(&at.name)),
                    pasos: ops.into_iter().map(|o| Paso { texto: format!("Cambio: {o}"), rango: rango_todo.clone() }).collect(),
                    advertencias: Vec::new(),
                }
            }
            Statement::Drop { object_type, names, cascade, .. } => {
                let que = match object_type {
                    ObjectType::Table => "la tabla",
                    ObjectType::View => "la vista",
                    ObjectType::MaterializedView => "la vista materializada",
                    ObjectType::Index => "el índice",
                    ObjectType::Schema => "el esquema",
                    ObjectType::Database => "la base de datos",
                    ObjectType::Sequence => "la secuencia",
                    _ => "el objeto",
                };
                let nombres: Vec<String> = names.iter().map(|n| format!("**{}**", nombre_objeto(n))).collect();
                let mut advertencias = Vec::new();
                if matches!(object_type, ObjectType::Table | ObjectType::Schema | ObjectType::Database) {
                    advertencias.push("Borra también todos los datos que contiene".into());
                }
                if *cascade {
                    advertencias.push("CASCADE: borra además lo que dependa de ello".into());
                }
                Explicacion { resumen: format!("Borra {que} {}", lista_y(&nombres)), pasos: Vec::new(), advertencias }
            }
            Statement::Truncate(t) => {
                let nombres: Vec<String> = t.table_names.iter().map(|n| format!("**{}**", nombre_objeto(&n.name))).collect();
                Explicacion {
                    resumen: format!("Vacía {}", lista_y(&nombres)),
                    pasos: vec![Paso { texto: "Borra todas las filas de golpe, más rápido que DELETE y sin disparadores".into(), rango: rango_todo.clone() }],
                    advertencias: vec!["Borra todas las filas".into()],
                }
            }
            Statement::StartTransaction { .. } => Explicacion {
                resumen: "Empieza una transacción".into(),
                pasos: vec![Paso { texto: "Los cambios que siguen no son definitivos hasta COMMIT; ROLLBACK los deshace".into(), rango: rango_todo.clone() }],
                advertencias: Vec::new(),
            },
            Statement::Commit { .. } => Explicacion {
                resumen: "Confirma la transacción".into(),
                pasos: vec![Paso { texto: "Los cambios hechos desde el BEGIN quedan guardados".into(), rango: rango_todo.clone() }],
                advertencias: Vec::new(),
            },
            Statement::Rollback { savepoint, .. } => Explicacion {
                resumen: match savepoint {
                    Some(s) => format!("Deshace los cambios hasta el punto {}", s.value),
                    None => "Deshace la transacción".into(),
                },
                pasos: Vec::new(),
                advertencias: Vec::new(),
            },
            otro => {
                let clase = match clasificar(self.d, &otro.to_string()) {
                    ClaseSentencia::Lectura => "Consulta información",
                    ClaseSentencia::Modificacion => "Modifica datos",
                    ClaseSentencia::Definicion => "Cambia la estructura de la base de datos",
                    ClaseSentencia::Transaccion => "Controla la transacción",
                    ClaseSentencia::Otra => "Sentencia de administración o propia del motor",
                };
                Explicacion { resumen: clase.into(), pasos: vec![Paso { texto: codigo(otro), rango: rango_todo }], advertencias: Vec::new() }
            }
        }
    }

    /// Resumen y pasos de una consulta.
    fn consulta(&mut self, q: &Query) -> (String, Vec<Paso>) {
        let mut pasos = Vec::new();
        if let Some(w) = &q.with {
            for c in &w.cte_tables {
                let (r, _) = self.consulta(&c.query);
                let rec = if w.recursive { " (recursiva)" } else { "" };
                pasos.push(Paso { texto: format!("Primero prepara **{}**{rec}: {}", c.alias.name.value, minuscula(&r)), rango: self.rango(c.query.span()) });
            }
        }
        let (mut resumen, mut cuerpo, limitada_top): (String, Vec<Paso>, Option<String>) = match q.body.as_ref() {
            SetExpr::Select(s) => {
                let (r, p) = self.select(s);
                let top = s.top.as_ref().and_then(|t| t.quantity.as_ref()).map(|x| match x {
                    TopQuantity::Expr(e) => e.to_string(),
                    TopQuantity::Constant(n) => n.to_string(),
                });
                (r, p, top)
            }
            otro => {
                let (r, p) = self.conjunto(otro);
                (r, p, None)
            }
        };
        pasos.append(&mut cuerpo);
        if let Some(OrderBy { kind: OrderByKind::Expressions(v), .. }) = &q.order_by {
            let partes: Vec<String> = v
                .iter()
                .map(|o| {
                    let dir = match o.options.sort {
                        Some(OrderBySort::Desc) => "de mayor a menor",
                        _ => "de menor a mayor",
                    };
                    let nulos = match o.options.nulls_first {
                        Some(true) => ", los NULL primero",
                        Some(false) => ", los NULL al final",
                        None => "",
                    };
                    format!("{} {dir}{nulos}", codigo(&o.expr))
                })
                .collect();
            if !partes.is_empty() {
                pasos.push(Paso { texto: format!("Ordena por {}", lista_y(&partes)), rango: q.order_by.as_ref().and_then(|o| self.rango(o.span())) });
            }
        }
        let mut limite: Option<String> = limitada_top;
        let mut salto: Option<String> = None;
        match &q.limit_clause {
            Some(LimitClause::LimitOffset { limit, offset, .. }) => {
                if let Some(l) = limit {
                    limite = Some(l.to_string());
                }
                if let Some(o) = offset {
                    salto = Some(o.value.to_string());
                }
            }
            Some(LimitClause::OffsetCommaLimit { offset, limit }) => {
                limite = Some(limit.to_string());
                salto = Some(offset.to_string());
            }
            None => {}
        }
        if let Some(f) = &q.fetch
            && let Some(x) = &f.quantity
        {
            limite = Some(x.to_string());
        }
        let limite = limite.filter(|l| l != "-1" && l.len() < 19);
        if let Some(s) = &salto {
            pasos.push(Paso { texto: format!("Se salta las {s} primeras filas"), rango: q.limit_clause.as_ref().and_then(|l| self.rango(l.span())) });
        }
        if let Some(l) = &limite {
            pasos.push(Paso { texto: format!("Devuelve como mucho {l} filas"), rango: q.limit_clause.as_ref().and_then(|x| self.rango(x.span())) });
            resumen.push_str(&format!(", las {l} primeras"));
        }
        (resumen, pasos)
    }

    fn conjunto(&mut self, se: &SetExpr) -> (String, Vec<Paso>) {
        match se {
            SetExpr::Select(s) => self.select(s),
            SetExpr::Query(q) => self.consulta(q),
            SetExpr::SetOperation { left, op, set_quantifier, right } => {
                let (ri, mut pi) = self.conjunto(left);
                let (rd, mut pd) = self.conjunto(right);
                let todas = matches!(set_quantifier, SetQuantifier::All);
                let (resumen, paso) = match op {
                    SetOperator::Union => (
                        format!("Junta dos consultas: {} y {}", minuscula(&ri), minuscula(&rd)),
                        if todas { "Junta los resultados de las dos, conservando las filas repetidas (UNION ALL)" } else { "Junta los resultados de las dos y quita las filas repetidas (UNION)" },
                    ),
                    SetOperator::Except | SetOperator::Minus => (
                        format!("Filas de la primera consulta que no salen en la segunda ({})", minuscula(&ri)),
                        "Quita del primer resultado las filas que también salen en el segundo (EXCEPT)",
                    ),
                    SetOperator::Intersect => (
                        format!("Filas comunes a dos consultas ({})", minuscula(&ri)),
                        "Se queda con las filas que salen en los dos resultados (INTERSECT)",
                    ),
                };
                let mut pasos = vec![Paso { texto: format!("Primera consulta: {}", minuscula(&ri)), rango: self.rango(left.span()) }];
                pasos.extend(pi.drain(..).map(|p| Paso { texto: format!("· {}", p.texto), rango: p.rango }));
                pasos.push(Paso { texto: format!("Segunda consulta: {}", minuscula(&rd)), rango: self.rango(right.span()) });
                pasos.extend(pd.drain(..).map(|p| Paso { texto: format!("· {}", p.texto), rango: p.rango }));
                pasos.push(Paso { texto: paso.into(), rango: None });
                (resumen, pasos)
            }
            SetExpr::Values(v) => (format!("Devuelve {} filas escritas en la consulta", v.rows.len()), Vec::new()),
            SetExpr::Insert(s) | SetExpr::Update(s) | SetExpr::Delete(s) | SetExpr::Merge(s) => {
                let x = self.sentencia(s);
                (x.resumen, x.pasos)
            }
            SetExpr::Table(t) => (format!("Devuelve toda la tabla **{t}**"), Vec::new()),
        }
    }

    /// Paso de una unión.
    fn paso_union(&self, j: &Join, izquierda: &str) -> Paso {
        use JoinOperator as J;
        let nueva = self.nombre_origen(&j.relation);
        let corto = Self::nombre_corto(&j.relation);
        let cuando = |c: &JoinConstraint| -> String {
            match c {
                JoinConstraint::On(e) => {
                    let fk = self.sigue_foranea(j, e).map(|n| format!(" (sigue la clave foránea {n})")).unwrap_or_default();
                    format!(" cuando {}{fk}", codigo(e))
                }
                JoinConstraint::Using(cols) => {
                    format!(" cuando coinciden {}", lista_y(&cols.iter().map(|c| codigo(c)).collect::<Vec<_>>()))
                }
                JoinConstraint::Natural => " por las columnas que se llaman igual".into(),
                JoinConstraint::None => String::new(),
            }
        };
        let texto = match &j.join_operator {
            J::Join(c) | J::Inner(c) if matches!(c, JoinConstraint::None) => {
                format!("La combina con {nueva}: cada fila con todas las de la otra (producto cartesiano)")
            }
            J::Join(c) | J::Inner(c) => format!("La une con {nueva}{}: solo las filas que tienen pareja en las dos", cuando(c)),
            J::Left(c) | J::LeftOuter(c) => format!(
                "Le añade {nueva}{}: todas las filas de {izquierda} aunque no tengan {corto} (lo que falte sale como NULL)",
                cuando(c)
            ),
            J::Right(c) | J::RightOuter(c) => {
                format!("Le añade {nueva}{}: todas las filas de {corto} aunque no tengan pareja en {izquierda}", cuando(c))
            }
            J::FullOuter(c) => format!("La une con {nueva}{}: todas las filas de las dos, tengan pareja o no", cuando(c)),
            J::CrossJoin(_) => format!("La combina con {nueva}: cada fila con todas las de la otra (producto cartesiano)"),
            J::CrossApply => format!("Para cada fila calcula {nueva} y se queda con las que dan resultado"),
            J::OuterApply => format!("Para cada fila calcula {nueva}, aunque no dé resultado"),
            J::Semi(c) | J::LeftSemi(c) | J::RightSemi(c) => format!("Se queda con las filas que tienen pareja en {nueva}{}", cuando(c)),
            J::Anti(c) | J::LeftAnti(c) | J::RightAnti(c) => format!("Se queda con las filas que no tienen pareja en {nueva}{}", cuando(c)),
            _ => format!("La une con {nueva}"),
        };
        Paso { texto, rango: self.union_rangos(self.rango(j.relation.span()), restriccion_de(&j.join_operator).and_then(|c| self.rango(c.span()))) }
    }

    /// Nombre de la clave foránea que sigue la condición de una unión, si
    /// el catálogo la conoce.
    fn sigue_foranea(&self, j: &Join, on: &Expr) -> Option<String> {
        let cat = self.cat?;
        let TableFactor::Table { name, .. } = &j.relation else {
            return None;
        };
        let nueva = self.tabla_cat(name)?;
        // Columnas de la nueva tabla en la condición.
        let texto = on.to_string().to_lowercase();
        for t in &cat.tablas {
            for (origen, f) in cat.foraneas_entre(&nueva.tabla, &t.tabla) {
                let cols = if *origen == nueva.tabla { &f.columnas } else { &f.columnas_destino };
                let otras = if *origen == nueva.tabla { &f.columnas_destino } else { &f.columnas };
                if cols.iter().chain(otras).all(|c| texto.contains(&c.to_lowercase())) {
                    return Some(f.nombre.clone().unwrap_or_else(|| format!("{} → {}", f.columnas.join(", "), f.destino.nombre)));
                }
            }
        }
        None
    }

    fn select(&mut self, s: &Select) -> (String, Vec<Paso>) {
        let mut pasos = Vec::new();
        // FROM
        let mut nombres_tablas: Vec<String> = Vec::new();
        let nombre_real = |f: &TableFactor| match f {
            TableFactor::Table { name, .. } => nombre_objeto(name),
            otro => Self::nombre_corto(otro),
        };
        for (i, twj) in s.from.iter().enumerate() {
            let origen = self.nombre_origen(&twj.relation);
            nombres_tablas.push(nombre_real(&twj.relation));
            if let TableFactor::Derived { subquery, .. } = &twj.relation {
                let (r, _) = self.consulta(subquery);
                pasos.push(Paso { texto: format!("Calcula {origen}: {}", minuscula(&r)), rango: self.rango(twj.relation.span()) });
            } else if i == 0 {
                pasos.push(Paso { texto: format!("Toma las filas de {origen}"), rango: self.rango(twj.relation.span()) });
            } else {
                pasos.push(Paso {
                    texto: format!("Las combina con {origen} (todas las combinaciones; el WHERE decide cuáles quedan)"),
                    rango: self.rango(twj.relation.span()),
                });
            }
            let izquierda = Self::nombre_corto(&twj.relation);
            for j in &twj.joins {
                nombres_tablas.push(nombre_real(&j.relation));
                pasos.push(self.paso_union(j, &izquierda));
            }
        }
        // WHERE
        if let Some(w) = &s.selection {
            let sub = if contiene_subconsulta(w) { " (con una subconsulta)" } else { "" };
            pasos.push(Paso { texto: format!("Se queda con las filas en las que {}{sub}", codigo(w)), rango: self.rango(w.span()) });
        }
        // Agregados y ventanas de la salida.
        let mut agregados: Vec<String> = Vec::new();
        let mut ventanas: Vec<String> = Vec::new();
        let mut columnas: Vec<String> = Vec::new();
        let mut asterisco = false;
        for item in &s.projection {
            let (e, alias) = match item {
                SelectItem::UnnamedExpr(e) => (e, None),
                SelectItem::ExprWithAlias { expr, alias } => (expr, Some(alias.value.clone())),
                SelectItem::Wildcard(_) => {
                    asterisco = true;
                    columnas.push("todas las columnas".into());
                    continue;
                }
                SelectItem::QualifiedWildcard(k, _) => {
                    columnas.push(format!("todas las columnas de {}", k.to_string().trim_end_matches(".*")));
                    continue;
                }
                otro => {
                    columnas.push(codigo(otro));
                    continue;
                }
            };
            describir_agregados(e, &mut agregados, &mut ventanas);
            columnas.push(match alias {
                Some(a) => format!("{} como **{a}**", codigo(e)),
                None => codigo(e),
            });
        }
        let grupo: Vec<String> = match &s.group_by {
            GroupByExpr::Expressions(v, _) => v.iter().map(|e| format!("**{e}**")).collect(),
            GroupByExpr::All(_) => vec!["todas las columnas que no son agregados".into()],
        };
        if !grupo.is_empty() {
            let calcula = if agregados.is_empty() { String::new() } else { format!(" y en cada grupo calcula {}", lista_y(&agregados)) };
            pasos.push(Paso {
                texto: format!("Las agrupa por {}{calcula}", lista_y(&grupo)),
                rango: match &s.group_by {
                    GroupByExpr::Expressions(v, _) => v.iter().map(|e| self.rango(e.span())).fold(None, |a, b| self.union_rangos(a, b)),
                    _ => None,
                },
            });
        } else if !agregados.is_empty() {
            pasos.push(Paso { texto: format!("Resume todas las filas en una sola: calcula {}", lista_y(&agregados)), rango: None });
        }
        if let Some(h) = &s.having {
            pasos.push(Paso { texto: format!("Se queda solo con los grupos en los que {}", codigo(h)), rango: self.rango(h.span()) });
        }
        for v in &ventanas {
            pasos.push(Paso { texto: format!("Calcula {v} sobre una ventana de filas, sin juntarlas"), rango: None });
        }
        let distinto = matches!(s.distinct, Some(Distinct::Distinct | Distinct::On(_)));
        let rango_salida = s.projection.iter().map(|i| self.rango(i.span())).fold(None, |a, b| self.union_rangos(a, b));
        pasos.push(Paso {
            texto: format!("Devuelve {}{}", lista_y(&columnas), if distinto { ", quitando las filas repetidas" } else { "" }),
            rango: rango_salida,
        });
        // Resumen.
        let tablas = lista_y(&nombres_tablas.iter().map(|t| format!("**{t}**")).collect::<Vec<_>>());
        let de = if tablas.is_empty() { String::new() } else { format!(" de {tablas}") };
        let mut resumen = if agregados.len() == 1 && agregados[0] == "cuántas filas hay" {
            format!("Cuenta las filas{de}")
        } else if !agregados.is_empty() {
            format!("Calcula {}{de}", lista_y(&agregados))
        } else if asterisco && columnas.len() == 1 {
            format!("Muestra todas las columnas{de}")
        } else if columnas.len() <= 4 {
            format!("Muestra {}{de}", lista_y(&columnas))
        } else {
            format!("Muestra {} columnas{de}", columnas.len())
        };
        if !grupo.is_empty() {
            resumen.push_str(&format!(" por {}", lista_y(&grupo)));
        }
        if let Some(w) = &s.selection {
            let t = w.to_string();
            if t.chars().count() <= 50 && !contiene_subconsulta(w) {
                resumen.push_str(&format!(" en las que {}", codigo(&t)));
            } else {
                resumen.push_str(" que cumplen una condición");
            }
        }
        if distinto {
            resumen.push_str(", sin repetir");
        }
        (resumen, pasos)
    }
}

fn restriccion_de(o: &JoinOperator) -> Option<&Expr> {
    use JoinOperator as J;
    match o {
        J::Join(JoinConstraint::On(e))
        | J::Inner(JoinConstraint::On(e))
        | J::Left(JoinConstraint::On(e))
        | J::LeftOuter(JoinConstraint::On(e))
        | J::Right(JoinConstraint::On(e))
        | J::RightOuter(JoinConstraint::On(e))
        | J::FullOuter(JoinConstraint::On(e)) => Some(e),
        _ => None,
    }
}

fn minuscula(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(p) => p.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn contiene_subconsulta(e: &Expr) -> bool {
    let t = e.to_string().to_uppercase();
    t.contains("(SELECT ") || t.contains("EXISTS (")
}

/// Agregados y funciones de ventana de una expresión, en palabras.
fn describir_agregados(e: &Expr, agregados: &mut Vec<String>, ventanas: &mut Vec<String>) {
    match e {
        Expr::Function(f) => {
            let nombre = f.name.to_string().to_uppercase();
            if f.over.is_some() {
                ventanas.push(codigo(e));
                return;
            }
            let (arg, distinto, asterisco) = match &f.args {
                FunctionArguments::List(l) => {
                    let d = matches!(l.duplicate_treatment, Some(DuplicateTreatment::Distinct));
                    match l.args.as_slice() {
                        [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)] => (String::new(), d, true),
                        [FunctionArg::Unnamed(FunctionArgExpr::Expr(x))] => (codigo(x), d, false),
                        _ => (String::new(), d, false),
                    }
                }
                _ => (String::new(), false, false),
            };
            let texto = match (nombre.as_str(), distinto, asterisco) {
                ("COUNT" | "COUNT_BIG", _, true) => Some("cuántas filas hay".to_string()),
                ("COUNT" | "COUNT_BIG", true, _) => Some(format!("cuántos valores distintos de {arg} hay")),
                ("COUNT" | "COUNT_BIG", false, _) => Some(format!("cuántos valores de {arg} hay (sin contar NULL)")),
                ("SUM", _, _) => Some(format!("la suma de {arg}")),
                ("AVG", _, _) => Some(format!("la media de {arg}")),
                ("MIN", _, _) => Some(format!("el mínimo de {arg}")),
                ("MAX", _, _) => Some(format!("el máximo de {arg}")),
                ("GROUP_CONCAT" | "STRING_AGG" | "LISTAGG", _, _) => Some(format!("la lista de {arg} unida en un texto")),
                ("ARRAY_AGG" | "JSON_AGG" | "JSONB_AGG" | "JSON_ARRAYAGG" | "JSON_GROUP_ARRAY", _, _) => {
                    Some(format!("la lista de {arg}"))
                }
                _ => None,
            };
            match texto {
                Some(t) => {
                    if !agregados.contains(&t) {
                        agregados.push(t);
                    }
                }
                None => {
                    if let FunctionArguments::List(l) = &f.args {
                        for a in &l.args {
                            if let FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) = a {
                                describir_agregados(x, agregados, ventanas);
                            }
                        }
                    }
                }
            }
        }
        Expr::BinaryOp { left, right, .. } => {
            describir_agregados(left, agregados, ventanas);
            describir_agregados(right, agregados, ventanas);
        }
        Expr::Nested(x) | Expr::UnaryOp { expr: x, .. } | Expr::Cast { expr: x, .. } => describir_agregados(x, agregados, ventanas),
        Expr::Case { conditions, else_result, .. } => {
            for c in conditions {
                describir_agregados(&c.result, agregados, ventanas);
            }
            if let Some(e) = else_result {
                describir_agregados(e, agregados, ventanas);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogo::ejemplo;

    fn una(d: Dialecto, sql: &str) -> Explicacion {
        let mut v = explicar(d, sql, Some(&ejemplo::tienda())).unwrap();
        assert_eq!(v.len(), 1);
        v.remove(0)
    }

    fn textos(e: &Explicacion) -> Vec<&str> {
        e.pasos.iter().map(|p| p.texto.as_str()).collect()
    }

    #[test]
    fn ejemplo_del_diseno() {
        let sql = "SELECT c.pais, count(*) FROM clientes c JOIN pedidos p ON p.cliente_id = c.id \
                   WHERE p.total > 100 GROUP BY c.pais ORDER BY 2 DESC LIMIT 5";
        let e = una(Dialecto::Postgres, sql);
        assert_eq!(e.resumen, "Cuenta las filas de **clientes** y **pedidos** por **c.pais** en las que `p.total > 100`, las 5 primeras");
        let t = textos(&e);
        assert_eq!(t[0], "Toma las filas de **clientes** (c)");
        assert_eq!(
            t[1],
            "La une con **pedidos** (p) cuando `p.cliente_id = c.id` (sigue la clave foránea pedidos_cliente_fk): solo las filas que tienen pareja en las dos"
        );
        assert_eq!(t[2], "Se queda con las filas en las que `p.total > 100`");
        assert_eq!(t[3], "Las agrupa por **c.pais** y en cada grupo calcula cuántas filas hay");
        assert_eq!(t[4], "Devuelve `c.pais` y `count(*)`");
        assert_eq!(t[5], "Ordena por `2` de mayor a menor");
        assert_eq!(t[6], "Devuelve como mucho 5 filas");
        // Los pasos enlazan con el SQL.
        let r = e.pasos[2].rango.clone().unwrap();
        assert_eq!(&sql[r], "p.total > 100");
        let r = e.pasos[0].rango.clone().unwrap();
        assert!(sql[r].starts_with("clientes"));
    }

    #[test]
    fn uniones_explicadas() {
        let e = una(Dialecto::Postgres, "SELECT * FROM clientes c LEFT JOIN pedidos p ON p.cliente_id = c.id");
        assert!(textos(&e)[1].contains("todas las filas de c aunque no tengan p"), "{:?}", textos(&e));
        let e = una(Dialecto::Postgres, "SELECT * FROM clientes c RIGHT JOIN pedidos p ON p.cliente_id = c.id");
        assert!(textos(&e)[1].contains("todas las filas de p aunque no tengan pareja en c"));
        let e = una(Dialecto::Postgres, "SELECT * FROM clientes c FULL JOIN pedidos p USING (id)");
        assert!(textos(&e)[1].contains("cuando coinciden `id`") && textos(&e)[1].contains("tengan pareja o no"));
        let e = una(Dialecto::Postgres, "SELECT * FROM clientes CROSS JOIN pedidos");
        assert!(textos(&e)[1].contains("producto cartesiano"));
        let e = una(Dialecto::Postgres, "SELECT * FROM clientes c, pedidos p WHERE p.cliente_id = c.id");
        assert!(textos(&e)[1].contains("todas las combinaciones"));
    }

    #[test]
    fn subconsultas_cte_union_y_ventanas() {
        let e = una(Dialecto::Postgres, "WITH grandes AS (SELECT * FROM pedidos WHERE total > 1000) SELECT count(*) FROM grandes");
        assert!(textos(&e)[0].starts_with("Primero prepara **grandes**: muestra todas las columnas de **pedidos**"), "{:?}", textos(&e));
        assert_eq!(e.resumen, "Cuenta las filas de **grandes**");
        let e = una(Dialecto::Postgres, "SELECT nombre FROM clientes UNION ALL SELECT pais FROM clientes");
        assert!(e.resumen.starts_with("Junta dos consultas"));
        assert!(textos(&e).iter().any(|t| t.contains("UNION ALL")));
        let e = una(Dialecto::Postgres, "SELECT nombre, row_number() OVER (ORDER BY nombre) FROM clientes");
        assert!(textos(&e).iter().any(|t| t.contains("sobre una ventana")));
        let e = una(Dialecto::Postgres, "SELECT * FROM clientes WHERE id IN (SELECT cliente_id FROM pedidos)");
        assert!(textos(&e)[1].ends_with("(con una subconsulta)"));
        assert!(e.resumen.ends_with("que cumplen una condición"));
        let e = una(Dialecto::Postgres, "SELECT DISTINCT pais FROM clientes");
        assert!(e.resumen.ends_with(", sin repetir"));
        let e = una(Dialecto::Postgres, "SELECT sum(total), avg(total), count(DISTINCT cliente_id) FROM pedidos");
        assert_eq!(
            e.resumen,
            "Calcula la suma de `total`, la media de `total` y cuántos valores distintos de `cliente_id` hay de **pedidos**"
        );
        let e = una(Dialecto::SqlServer, "SELECT TOP 3 * FROM pedidos ORDER BY total DESC");
        assert!(e.resumen.ends_with(", las 3 primeras"), "{}", e.resumen);
    }

    #[test]
    fn modificaciones_y_ddl() {
        let e = una(Dialecto::Postgres, "UPDATE clientes SET pais = 'ES' WHERE id = 3");
        assert_eq!(e.resumen, "Cambia pais en **clientes** de las filas que cumplen el WHERE");
        assert!(e.advertencias.is_empty());
        let e = una(Dialecto::Postgres, "UPDATE clientes SET pais = 'ES'");
        assert!(e.advertencias.iter().any(|a| a.contains("todas las filas")));
        let e = una(Dialecto::Postgres, "DELETE FROM pedidos");
        assert_eq!(e.resumen, "Borra todas las filas de **pedidos**");
        assert!(!e.advertencias.is_empty());
        let e = una(Dialecto::Postgres, "INSERT INTO clientes (id, nombre) VALUES (1, 'a'), (2, 'b')");
        assert_eq!(e.resumen, "Inserta 2 filas en **clientes**");
        let e = una(Dialecto::Postgres, "INSERT INTO clientes (id, nombre) SELECT id, 'x' FROM pedidos ON CONFLICT DO NOTHING");
        assert!(e.resumen.contains("resultado de una consulta"));
        assert!(textos(&e).iter().any(|t| t.contains("no hace nada")));
        let e = una(Dialecto::Postgres, "CREATE TABLE t (a int, b text)");
        assert_eq!(e.resumen, "Crea la tabla **t** con 2 columnas");
        let e = una(Dialecto::Postgres, "CREATE UNIQUE INDEX i ON clientes (nombre)");
        assert!(textos(&e)[0].contains("no deja repetir"));
        let e = una(Dialecto::Postgres, "DROP TABLE pedidos");
        assert_eq!(e.resumen, "Borra la tabla **pedidos**");
        assert!(!e.advertencias.is_empty());
        let e = una(Dialecto::Postgres, "BEGIN");
        assert_eq!(e.resumen, "Empieza una transacción");
        let e = una(Dialecto::Postgres, "ALTER TABLE clientes ADD COLUMN x int");
        assert!(e.resumen.starts_with("Modifica la tabla"));
    }

    #[test]
    fn errores_y_scripts() {
        assert!(matches!(explicar(Dialecto::Postgres, "SELEC 1", None), Err(Error::Sintaxis { .. })));
        let v = explicar(Dialecto::Postgres, "SELECT 1; SELEC 2; DELETE FROM t WHERE a = 1", None).unwrap();
        assert_eq!(v.len(), 3);
        assert!(v[1].resumen.contains("no se puede analizar"));
        assert!(explicar(Dialecto::Postgres, "", None).unwrap().is_empty());
        // Sin catálogo también explica (sin comentarios ni claves foráneas).
        let v = explicar(Dialecto::MySql, "SELECT a FROM t JOIN u ON u.t_id = t.id", None).unwrap();
        assert!(!v[0].pasos[1].texto.contains("clave foránea"));
    }
}
