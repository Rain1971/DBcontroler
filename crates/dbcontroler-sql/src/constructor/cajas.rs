//! Operaciones con cajas del constructor: agrupar varias en una
//! subconsulta, deshacerla, crear una vacía, comprobar las referencias a
//! columnas de subconsultas y ayudar con los índices.

use super::*;

/// Resultado de agrupar cajas en una subconsulta.
#[derive(Debug, Clone, PartialEq)]
pub struct Agrupado {
    /// Id de la caja nueva.
    pub id: IdNodo,
    /// Aviso si el resultado de la consulta puede cambiar (uniones
    /// externas que cruzan la agrupación).
    pub aviso: Option<String>,
}

/// Índice de una tabla, lo justo para el constructor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndiceCat {
    pub nombre: String,
    /// Columnas en orden (las expresiones se dejan tal cual: no coinciden
    /// con ninguna columna).
    pub columnas: Vec<String>,
    pub unico: bool,
    pub primario: bool,
}

/// Cómo está indexada una columna.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MarcaIndice {
    /// Es la primera columna de algún índice (el índice sirve para buscar
    /// por ella).
    pub encabeza: bool,
    /// Está en algún índice, pero no la primera.
    pub dentro: bool,
    /// Hay un índice único (o la clave primaria) solo con ella.
    pub unico: bool,
    /// Forma parte de la clave primaria.
    pub primario: bool,
}

impl MarcaIndice {
    /// ¿Algún índice la ayuda a buscar?
    pub fn util(&self) -> bool {
        self.encabeza
    }
}

/// Marca de índice de una columna según los índices de su tabla.
pub fn marca_indice(indices: &[IndiceCat], columna: &str) -> MarcaIndice {
    let mut m = MarcaIndice::default();
    for i in indices {
        for (k, c) in i.columnas.iter().enumerate() {
            if !c.eq_ignore_ascii_case(columna) {
                continue;
            }
            if k == 0 {
                m.encabeza = true;
                if i.unico && i.columnas.len() == 1 {
                    m.unico = true;
                }
            } else {
                m.dentro = true;
            }
            if i.primario {
                m.primario = true;
            }
        }
    }
    m
}

/// Aviso sobre índices para una unión o un filtro.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvisoIndice {
    /// Posición de la unión en [`ModeloConsulta::uniones`], si el aviso es de
    /// una unión.
    pub union: Option<usize>,
    pub nodo: IdNodo,
    pub columna: String,
    pub mensaje: String,
}

/// Filas a partir de las cuales un filtro sin índice merece un aviso.
const FILAS_PARA_AVISAR: u64 = 5_000;

/// Avisos de uniones y filtros que no pueden usar ningún índice. `indices`
/// da los índices de una tabla real (`None` si aún no se conocen: entonces
/// no se avisa). Las columnas de las subconsultas se siguen hasta su tabla
/// real.
pub fn avisos_indices(m: &ModeloConsulta, cat: &Catalogo, indices: &dyn Fn(&RefTabla) -> Option<Vec<IndiceCat>>) -> Vec<AvisoIndice> {
    let columnas: Vec<(IdNodo, Vec<ColumnaNodo>)> = m.tablas.iter().map(|n| (n.id, columnas_nodo(cat, n))).collect();
    let origen = |nodo: IdNodo, col: &str| -> Option<(RefTabla, String)> {
        columnas.iter().find(|(id, _)| *id == nodo)?.1.iter().find(|c| c.nombre.eq_ignore_ascii_case(col))?.origen.clone()
    };
    // ¿Alguna de estas columnas (de un lado de una unión) encabeza un índice?
    // None = no se sabe.
    let indexado = |nodo: IdNodo, cols: &[&str]| -> Option<bool> {
        let mut alguna_conocida = false;
        for c in cols {
            let Some((t, oc)) = origen(nodo, c) else { continue };
            let Some(ix) = indices(&t) else { return None };
            alguna_conocida = true;
            if marca_indice(&ix, &oc).encabeza {
                return Some(true);
            }
        }
        alguna_conocida.then_some(false)
    };
    let alias = |id: IdNodo| m.nodo(id).map(|n| n.alias.clone()).unwrap_or_default();
    let mut v = Vec::new();
    for (i, u) in m.uniones.iter().enumerate() {
        if u.tipo == TipoUnion::Cruzada || u.parejas.is_empty() {
            continue;
        }
        let izq: Vec<&str> = u.parejas.iter().map(|p| p.0.as_str()).collect();
        let der: Vec<&str> = u.parejas.iter().map(|p| p.1.as_str()).collect();
        if let (Some(false), Some(false)) = (indexado(u.izquierda, &izq), indexado(u.derecha, &der)) {
            v.push(AvisoIndice {
                union: Some(i),
                nodo: u.derecha,
                columna: u.parejas[0].1.clone(),
                mensaje: format!(
                    "La unión de {}.{} con {}.{} no tiene índice en ningún lado: con muchas filas será lenta. Cree un índice en una de las dos columnas.",
                    alias(u.izquierda),
                    u.parejas[0].0,
                    alias(u.derecha),
                    u.parejas[0].1
                ),
            });
        }
    }
    let mut filtros = Vec::new();
    recoger_condiciones(&m.filtro, &mut filtros);
    for c in filtros {
        if c.desactivada || c.agregado.is_some() {
            continue;
        }
        let Expresion::Columna(rc) = &c.izquierda else { continue };
        let busca = matches!(
            c.operador,
            Operador::Igual
                | Operador::Menor
                | Operador::MenorIgual
                | Operador::Mayor
                | Operador::MayorIgual
                | Operador::En
                | Operador::Entre
                | Operador::EmpiezaPor
                | Operador::EsNulo
        );
        if !busca {
            continue;
        }
        let Some((t, oc)) = origen(rc.nodo, &rc.columna) else { continue };
        let Some(ix) = indices(&t) else { continue };
        let filas = cat.tabla(t.esquema.as_deref(), &t.nombre).and_then(|x| x.filas_aprox).unwrap_or(0);
        if filas >= FILAS_PARA_AVISAR && !marca_indice(&ix, &oc).encabeza && !v.iter().any(|a: &AvisoIndice| a.nodo == rc.nodo && a.columna == rc.columna) {
            v.push(AvisoIndice {
                union: None,
                nodo: rc.nodo,
                columna: rc.columna.clone(),
                mensaje: format!(
                    "El filtro por {}.{} no puede usar ningún índice: recorrerá las ~{filas} filas de {}.",
                    alias(rc.nodo),
                    rc.columna,
                    t.nombre
                ),
            });
        }
    }
    v
}

fn recoger_condiciones<'a>(g: &'a GrupoCondiciones, v: &mut Vec<&'a Condicion>) {
    for e in &g.elementos {
        match e {
            ElementoFiltro::Condicion(c) => v.push(c),
            ElementoFiltro::Grupo(s) => recoger_condiciones(s, v),
        }
    }
}

/// Recorre las referencias a columnas de un nivel del modelo (sin entrar
/// en sus subconsultas ni en las uniones).
fn visitar_refs(m: &mut ModeloConsulta, f: &mut dyn FnMut(&mut RefColumna)) {
    fn en_expr(e: &mut Expresion, f: &mut dyn FnMut(&mut RefColumna)) {
        if let Expresion::Columna(rc) = e {
            f(rc);
        }
    }
    fn en_grupo(g: &mut GrupoCondiciones, f: &mut dyn FnMut(&mut RefColumna)) {
        for e in &mut g.elementos {
            match e {
                ElementoFiltro::Condicion(c) => {
                    en_expr(&mut c.izquierda, f);
                    if let ValorFiltro::Columna(rc) = &mut c.valor {
                        f(rc);
                    }
                }
                ElementoFiltro::Grupo(s) => en_grupo(s, f),
            }
        }
    }
    for c in &mut m.columnas {
        en_expr(&mut c.expresion, f);
    }
    for o in &mut m.orden {
        en_expr(&mut o.expresion, f);
    }
    for e in &mut m.agrupar {
        en_expr(e, f);
    }
    en_grupo(&mut m.filtro, f);
    en_grupo(&mut m.filtro_grupos, f);
}

/// Referencias a columnas de un nivel (copiadas).
fn refs(m: &ModeloConsulta) -> Vec<RefColumna> {
    let mut v = Vec::new();
    let mut copia = m.clone();
    visitar_refs(&mut copia, &mut |rc| v.push(rc.clone()));
    v
}

/// Textos libres de un nivel (expresiones y valores escritos a mano).
fn textos_libres(m: &ModeloConsulta) -> Vec<String> {
    fn en_grupo(g: &GrupoCondiciones, v: &mut Vec<String>) {
        for e in &g.elementos {
            match e {
                ElementoFiltro::Condicion(c) => {
                    if let Expresion::Libre(t) = &c.izquierda {
                        v.push(t.clone());
                    }
                    if let ValorFiltro::Libre(t) = &c.valor {
                        v.push(t.clone());
                    }
                }
                ElementoFiltro::Grupo(s) => en_grupo(s, v),
            }
        }
    }
    let mut v = Vec::new();
    let libre = |e: &Expresion| match e {
        Expresion::Libre(t) => Some(t.clone()),
        _ => None,
    };
    v.extend(m.columnas.iter().filter_map(|c| libre(&c.expresion)));
    v.extend(m.orden.iter().filter_map(|o| libre(&o.expresion)));
    v.extend(m.agrupar.iter().filter_map(libre));
    en_grupo(&m.filtro, &mut v);
    en_grupo(&m.filtro_grupos, &mut v);
    v
}

/// ¿El texto nombra el alias como calificador (`alias.` o `"alias".`)?
fn usa_alias(texto: &str, alias: &str) -> bool {
    let t = texto.to_lowercase();
    let a = alias.to_lowercase();
    for (envoltura_i, envoltura_d) in [("", ""), ("\"", "\""), ("`", "`"), ("[", "]")] {
        let buscado = format!("{envoltura_i}{a}{envoltura_d}.");
        let mut desde = 0;
        while let Some(p) = t[desde..].find(&buscado) {
            let i = desde + p;
            let antes = t[..i].chars().next_back();
            if envoltura_i.is_empty() && antes.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
                desde = i + buscado.len();
                continue;
            }
            return true;
        }
    }
    false
}

/// Alias libre con un prefijo (`sub1`, `sub2`…).
fn alias_libre(m: &ModeloConsulta, prefijo: &str) -> String {
    (1..)
        .map(|k| format!("{prefijo}{k}"))
        .find(|a| !m.tablas.iter().any(|n| n.alias.eq_ignore_ascii_case(a)))
        .unwrap_or_else(|| prefijo.to_string())
}

/// Añade una subconsulta vacía al lienzo y devuelve su id.
pub fn nueva_subconsulta(m: &mut ModeloConsulta, x: f32, y: f32) -> IdNodo {
    let id = m.id_libre();
    let alias = alias_libre(m, "sub");
    m.tablas.push(NodoTabla {
        id,
        tabla: RefTabla::new(None, &alias),
        alias,
        x,
        y,
        plegada: false,
        subconsulta: Some(Box::new(ModeloConsulta { agrupacion_automatica: true, ..Default::default() })),
    });
    id
}

/// Agrupa las cajas `ids` en una subconsulta: pasan dentro con las uniones
/// entre ellas, la subconsulta saca las columnas que se usan fuera (o
/// todas, con `SELECT *`) y las uniones con el resto de cajas, las columnas,
/// los filtros y el orden pasan a usar la caja nueva. Los filtros se quedan
/// fuera para no cambiar el resultado.
pub fn agrupar_en_subconsulta(m: &mut ModeloConsulta, cat: &Catalogo, ids: &[IdNodo]) -> Result<Agrupado> {
    let mut sel: Vec<IdNodo> = Vec::new();
    for id in ids {
        if m.nodo(*id).is_some() && !sel.contains(id) {
            sel.push(*id);
        }
    }
    if sel.is_empty() {
        return Err(Error::Invalido("Elija las cajas que quiere agrupar".into()));
    }
    let alias_de = |id: IdNodo| m.nodo(id).map(|n| n.alias.clone()).unwrap_or_default();
    for t in textos_libres(m) {
        for id in &sel {
            let a = alias_de(*id);
            if usa_alias(&t, &a) {
                return Err(Error::Invalido(format!(
                    "La expresión «{}» usa {a}: no se puede pasar a la subconsulta. Cámbiela o deje {a} fuera de la agrupación.",
                    t.trim()
                )));
            }
        }
    }
    // Columnas que hacen falta fuera, en orden de aparición.
    let mut necesarias: Vec<RefColumna> = Vec::new();
    let anadir = |rc: RefColumna, v: &mut Vec<RefColumna>| {
        if sel.contains(&rc.nodo) && !v.iter().any(|x| x.nodo == rc.nodo && x.columna.eq_ignore_ascii_case(&rc.columna)) {
            v.push(rc);
        }
    };
    let todas_de = |id: IdNodo| -> Vec<RefColumna> {
        m.nodo(id).map(|n| columnas_nodo(cat, n).into_iter().map(|c| RefColumna { nodo: id, columna: c.nombre }).collect()).unwrap_or_default()
    };
    let fuera_todas = m.columnas.is_empty() || m.columnas.iter().any(|c| c.visible && matches!(c.expresion, Expresion::Todas(None)) && c.agregado.is_none());
    if fuera_todas {
        for id in &sel {
            for rc in todas_de(*id) {
                anadir(rc, &mut necesarias);
            }
        }
    }
    for c in &m.columnas {
        if let Expresion::Todas(Some(id)) = c.expresion
            && sel.contains(&id)
        {
            for rc in todas_de(id) {
                anadir(rc, &mut necesarias);
            }
        }
    }
    for rc in refs(m) {
        anadir(rc, &mut necesarias);
    }
    for u in &m.uniones {
        let (a, b) = (sel.contains(&u.izquierda), sel.contains(&u.derecha));
        if a && !b {
            for p in &u.parejas {
                anadir(RefColumna { nodo: u.izquierda, columna: p.0.clone() }, &mut necesarias);
            }
        } else if b && !a {
            for p in &u.parejas {
                anadir(RefColumna { nodo: u.derecha, columna: p.1.clone() }, &mut necesarias);
            }
        }
    }
    if necesarias.is_empty() {
        for id in &sel {
            for rc in todas_de(*id) {
                anadir(rc, &mut necesarias);
            }
        }
    }
    // Nombres de salida: el de la columna o, si se repite, alias_columna.
    let mut nombres: Vec<(RefColumna, String)> = Vec::new();
    for rc in &necesarias {
        let repetida = necesarias.iter().any(|x| x.nodo != rc.nodo && x.columna.eq_ignore_ascii_case(&rc.columna));
        let base = if repetida { format!("{}_{}", alias_de(rc.nodo), rc.columna) } else { rc.columna.clone() };
        let mut nombre = base.clone();
        let mut k = 2;
        while nombres.iter().any(|(_, n)| n.eq_ignore_ascii_case(&nombre)) {
            nombre = format!("{base}_{k}");
            k += 1;
        }
        nombres.push((rc.clone(), nombre));
    }
    let nombre_de = |rc: &RefColumna| -> Option<String> {
        nombres.iter().find(|(x, _)| x.nodo == rc.nodo && x.columna.eq_ignore_ascii_case(&rc.columna)).map(|(_, n)| n.clone())
    };
    // ¿Puede cambiar el resultado?
    let externa = m.uniones.iter().any(|u| {
        (sel.contains(&u.izquierda) || sel.contains(&u.derecha)) && !matches!(u.tipo, TipoUnion::Interna | TipoUnion::Cruzada)
    });
    let aviso = externa.then(|| {
        "Hay uniones externas (LEFT/RIGHT/FULL) en la agrupación o con ella: compruebe que el resultado sigue siendo el que espera.".to_string()
    });
    // Modelo de dentro.
    let (minx, miny) = sel
        .iter()
        .filter_map(|id| m.nodo(*id))
        .fold((f32::MAX, f32::MAX), |(x, y), n| (x.min(n.x), y.min(n.y)));
    let dentro = ModeloConsulta {
        tablas: m
            .tablas
            .iter()
            .filter(|n| sel.contains(&n.id))
            .cloned()
            .map(|mut n| {
                n.x = n.x - minx + 40.0;
                n.y = n.y - miny + 30.0;
                n
            })
            .collect(),
        uniones: m.uniones.iter().filter(|u| sel.contains(&u.izquierda) && sel.contains(&u.derecha)).cloned().collect(),
        columnas: nombres
            .iter()
            .map(|(rc, n)| ColumnaSalida {
                expresion: Expresion::Columna(rc.clone()),
                agregado: None,
                alias: (n != &rc.columna).then(|| n.clone()),
                visible: true,
            })
            .collect(),
        agrupacion_automatica: true,
        ..Default::default()
    };
    // Fuera.
    let nuevo = m.id_libre();
    let posicion = m.tablas.iter().position(|n| sel.contains(&n.id)).unwrap_or(0);
    m.tablas.retain(|n| !sel.contains(&n.id));
    let alias = alias_libre(m, "sub");
    m.tablas.insert(
        posicion.min(m.tablas.len()),
        NodoTabla {
            id: nuevo,
            tabla: RefTabla::new(None, &alias),
            alias,
            x: minx,
            y: miny,
            plegada: false,
            subconsulta: Some(Box::new(dentro)),
        },
    );
    m.uniones.retain(|u| !(sel.contains(&u.izquierda) && sel.contains(&u.derecha)));
    for u in &mut m.uniones {
        if sel.contains(&u.izquierda) {
            let viejo = u.izquierda;
            for p in &mut u.parejas {
                p.0 = nombre_de(&RefColumna { nodo: viejo, columna: p.0.clone() }).unwrap_or_else(|| p.0.clone());
            }
            u.izquierda = nuevo;
        }
        if sel.contains(&u.derecha) {
            let viejo = u.derecha;
            for p in &mut u.parejas {
                p.1 = nombre_de(&RefColumna { nodo: viejo, columna: p.1.clone() }).unwrap_or_else(|| p.1.clone());
            }
            u.derecha = nuevo;
        }
    }
    visitar_refs(m, &mut |rc| {
        if sel.contains(&rc.nodo)
            && let Some(n) = nombre_de(rc)
        {
            *rc = RefColumna { nodo: nuevo, columna: n };
        }
    });
    // `x.*` de una caja agrupada: sus columnas, ya con el nombre de fuera.
    let mut columnas = Vec::new();
    for c in std::mem::take(&mut m.columnas) {
        match c.expresion {
            Expresion::Todas(Some(id)) if sel.contains(&id) => {
                if c.agregado.is_some() {
                    columnas.push(ColumnaSalida { expresion: Expresion::Todas(Some(nuevo)), ..c });
                    continue;
                }
                for rc in todas_de_nombres(&nombres, id) {
                    columnas.push(ColumnaSalida {
                        expresion: Expresion::Columna(RefColumna { nodo: nuevo, columna: rc }),
                        agregado: None,
                        alias: None,
                        visible: c.visible,
                    });
                }
            }
            _ => columnas.push(c),
        }
    }
    m.columnas = columnas;
    for o in &mut m.orden {
        if let Expresion::Todas(Some(id)) = o.expresion
            && sel.contains(&id)
        {
            o.expresion = Expresion::Todas(Some(nuevo));
        }
    }
    Ok(Agrupado { id: nuevo, aviso })
}

fn todas_de_nombres(nombres: &[(RefColumna, String)], id: IdNodo) -> Vec<String> {
    nombres.iter().filter(|(rc, _)| rc.nodo == id).map(|(_, n)| n.clone()).collect()
}

/// Deshace una subconsulta: sus cajas, uniones y filtros pasan al nivel de
/// fuera. Solo se puede si el resultado no cambia: sin agregados,
/// DISTINCT, orden ni límite, sin uniones externas con ella si tiene
/// filtros o varias tablas, y sin uniones externas dentro si se une con
/// otras cajas.
pub fn deshacer_subconsulta(m: &mut ModeloConsulta, cat: &Catalogo, id: IdNodo) -> Result<()> {
    let Some(n) = m.nodo(id).cloned() else {
        return Err(Error::Invalido("Esa caja ya no está".into()));
    };
    let Some(s) = n.subconsulta.as_deref().cloned() else {
        return Err(Error::Invalido(format!("{} no es una subconsulta", n.alias)));
    };
    if s.tablas.is_empty() {
        return Err(Error::Invalido(format!("La subconsulta {} está vacía: quítela si no la necesita", n.alias)));
    }
    if s.distintas
        || s.limite.is_some()
        || s.desplazamiento.is_some()
        || !s.orden.is_empty()
        || !s.agrupar.is_empty()
        || !s.filtro_grupos.elementos.is_empty()
        || s.columnas.iter().any(|c| c.visible && c.agregado.is_some())
    {
        return Err(Error::Invalido(format!(
            "No se puede deshacer {}: tiene agregados, DISTINCT, orden o límite y el resultado cambiaría",
            n.alias
        )));
    }
    let tiene_filtro = s.filtro.elementos.iter().any(|e| !matches!(e, ElementoFiltro::Condicion(c) if c.desactivada));
    let externa = m.uniones.iter().any(|u| (u.izquierda == id || u.derecha == id) && !matches!(u.tipo, TipoUnion::Interna | TipoUnion::Cruzada));
    if externa && (tiene_filtro || s.tablas.len() > 1) {
        return Err(Error::Invalido(format!(
            "No se puede deshacer {}: está unida con una unión externa y sus filtros o uniones cambiarían el resultado",
            n.alias
        )));
    }
    // Una unión externa dentro, una vez fuera, se encadena con las uniones
    // de la caja y puede volverse RIGHT JOIN o perder su efecto.
    let externa_dentro = s.uniones.iter().any(|u| !matches!(u.tipo, TipoUnion::Interna | TipoUnion::Cruzada));
    let unida_fuera = m.uniones.iter().any(|u| u.izquierda == id || u.derecha == id);
    if externa_dentro && unida_fuera {
        return Err(Error::Invalido(format!(
            "No se puede deshacer {}: tiene uniones externas (LEFT/RIGHT/FULL) dentro y al sacarlas cambiaría el resultado",
            n.alias
        )));
    }
    for t in textos_libres(m) {
        if usa_alias(&t, &n.alias) {
            return Err(Error::Invalido(format!("La expresión «{}» usa {}: cámbiela antes de deshacer la subconsulta", t.trim(), n.alias)));
        }
    }
    // Con SELECT * fuera, las columnas calculadas de dentro desaparecerían.
    let fuera_todas = m.columnas.is_empty() || m.columnas.iter().any(|c| c.visible && c.agregado.is_none() && c.expresion == Expresion::Todas(None));
    if fuera_todas && s.columnas.iter().any(|c| c.visible && matches!(c.expresion, Expresion::Libre(_))) {
        return Err(Error::Invalido(format!(
            "No se puede deshacer {}: saca columnas calculadas y fuera se piden todas las columnas (*)",
            n.alias
        )));
    }
    // Ids y alias nuevos para las cajas de dentro.
    let textos_dentro = textos_libres(&s);
    let mut siguiente = m.id_libre();
    let mut ids: Vec<(IdNodo, IdNodo)> = Vec::new();
    let mut alias_fuera: Vec<String> = m.tablas.iter().filter(|x| x.id != id).map(|x| x.alias.clone()).collect();
    let mut nuevas: Vec<NodoTabla> = Vec::new();
    for t in &s.tablas {
        let mut t = t.clone();
        ids.push((t.id, siguiente));
        t.id = siguiente;
        siguiente += 1;
        if alias_fuera.iter().any(|a| a.eq_ignore_ascii_case(&t.alias)) {
            // Los textos escritos a mano dentro seguirían usando el alias
            // viejo, que fuera es otra tabla.
            if let Some(x) = textos_dentro.iter().find(|x| usa_alias(x, &t.alias)) {
                return Err(Error::Invalido(format!(
                    "No se puede deshacer {}: la expresión «{}» usa {}, que fuera ya es otra tabla",
                    n.alias,
                    x.trim(),
                    t.alias
                )));
            }
            t.alias = alias_para(&t.tabla.nombre, &alias_fuera);
        }
        alias_fuera.push(t.alias.clone());
        t.x = n.x + (t.x - 40.0).max(0.0);
        t.y = n.y + (t.y - 30.0).max(0.0);
        nuevas.push(t);
    }
    let nuevo_id = |viejo: IdNodo| ids.iter().find(|(a, _)| *a == viejo).map(|(_, b)| *b).unwrap_or(viejo);
    let mut dentro = s.clone();
    visitar_refs(&mut dentro, &mut |rc| rc.nodo = nuevo_id(rc.nodo));
    for e in dentro.columnas.iter_mut().map(|c| &mut c.expresion).chain(dentro.orden.iter_mut().map(|o| &mut o.expresion)).chain(dentro.agrupar.iter_mut()) {
        if let Expresion::Todas(Some(t)) = e {
            *t = nuevo_id(*t);
        }
    }
    for u in &mut dentro.uniones {
        u.izquierda = nuevo_id(u.izquierda);
        u.derecha = nuevo_id(u.derecha);
    }
    // Qué columna de dentro es cada nombre de fuera.
    let mut mapa: Vec<(String, RefColumna)> = Vec::new();
    let todas = |nodo: IdNodo| -> Vec<(String, RefColumna)> {
        nuevas
            .iter()
            .filter(|t| t.id == nodo)
            .flat_map(|t| columnas_nodo(cat, t).into_iter().map(move |c| (c.nombre.clone(), RefColumna { nodo: t.id, columna: c.nombre })))
            .collect()
    };
    if dentro.columnas.is_empty() {
        for t in &nuevas {
            mapa.extend(todas(t.id));
        }
    } else {
        let nombres = nombres_salida(&dentro);
        for (c, nombre) in dentro.columnas.iter().zip(nombres).filter(|(c, _)| c.visible) {
            match &c.expresion {
                Expresion::Columna(rc) => {
                    if let Some(nombre) = nombre {
                        mapa.push((nombre, rc.clone()));
                    }
                }
                Expresion::Todas(Some(t)) => mapa.extend(todas(*t)),
                Expresion::Todas(None) => {
                    for t in &nuevas {
                        mapa.extend(todas(t.id));
                    }
                }
                Expresion::Libre(_) => {}
            }
        }
    }
    let buscar = |nombre: &str| mapa.iter().find(|(n, _)| n.eq_ignore_ascii_case(nombre)).map(|(_, rc)| rc.clone());
    // Antes de tocar nada: todo lo de fuera tiene que encontrar su columna.
    for rc in refs(m).into_iter().filter(|rc| rc.nodo == id) {
        if buscar(&rc.columna).is_none() {
            return Err(Error::Invalido(format!(
                "{}.{} es una columna calculada de la subconsulta: no se puede deshacer",
                n.alias, rc.columna
            )));
        }
    }
    for u in m.uniones.iter().filter(|u| u.izquierda == id || u.derecha == id) {
        for p in &u.parejas {
            let c = if u.izquierda == id { &p.0 } else { &p.1 };
            if buscar(c).is_none() {
                return Err(Error::Invalido(format!("La unión usa {}.{c}, que es una columna calculada: no se puede deshacer", n.alias)));
            }
        }
    }
    // Uniones de fuera: una por cada caja de dentro que toquen.
    let mut uniones = Vec::new();
    for u in std::mem::take(&mut m.uniones) {
        if u.izquierda != id && u.derecha != id {
            uniones.push(u);
            continue;
        }
        if u.parejas.is_empty() {
            // Cruzada: con la primera caja de dentro.
            let primera = nuevas[0].id;
            uniones.push(Union {
                izquierda: if u.izquierda == id { primera } else { u.izquierda },
                derecha: if u.derecha == id { primera } else { u.derecha },
                ..u
            });
            continue;
        }
        let mut por_nodo: Vec<(IdNodo, Vec<(String, String)>)> = Vec::new();
        for (a, b) in &u.parejas {
            let (nodo, a2, b2) = if u.izquierda == id {
                let rc = buscar(a).expect("comprobado");
                (rc.nodo, rc.columna, b.clone())
            } else {
                let rc = buscar(b).expect("comprobado");
                (rc.nodo, a.clone(), rc.columna)
            };
            match por_nodo.iter_mut().find(|(x, _)| *x == nodo) {
                Some((_, v)) => v.push((a2, b2)),
                None => por_nodo.push((nodo, vec![(a2, b2)])),
            }
        }
        for (nodo, parejas) in por_nodo {
            uniones.push(Union {
                tipo: u.tipo,
                izquierda: if u.izquierda == id { nodo } else { u.izquierda },
                derecha: if u.derecha == id { nodo } else { u.derecha },
                parejas,
                de_foranea: u.de_foranea,
            });
        }
    }
    uniones.extend(dentro.uniones.iter().cloned());
    m.uniones = uniones;
    visitar_refs(m, &mut |rc| {
        if rc.nodo == id
            && let Some(x) = buscar(&rc.columna)
        {
            *rc = x;
        }
    });
    // Lo que sacaba la subconsulta, con el nombre que tenía.
    let salida_de_sub = |c: &ColumnaSalida| -> Vec<ColumnaSalida> {
        if dentro.columnas.is_empty() {
            nuevas.iter().map(|t| ColumnaSalida { expresion: Expresion::Todas(Some(t.id)), ..c.clone() }).collect()
        } else {
            mapa.iter()
                .map(|(nombre, rc)| ColumnaSalida {
                    expresion: Expresion::Columna(rc.clone()),
                    agregado: c.agregado,
                    alias: (nombre != &rc.columna).then(|| nombre.clone()),
                    visible: c.visible,
                })
                .collect()
        }
    };
    // Con `*` fuera y columnas elegidas dentro, el `*` se cambia por las
    // columnas de cada caja para no sacar de más.
    if fuera_todas && !dentro.columnas.is_empty() {
        let todo = ColumnaSalida { expresion: Expresion::Todas(None), agregado: None, alias: None, visible: true };
        if m.columnas.is_empty() {
            m.columnas.push(todo);
        }
        let mut columnas = Vec::new();
        for c in std::mem::take(&mut m.columnas) {
            if c.expresion == Expresion::Todas(None) && c.agregado.is_none() {
                for t in &m.tablas {
                    if t.id == id {
                        columnas.extend(salida_de_sub(&c));
                    } else {
                        columnas.push(ColumnaSalida { expresion: Expresion::Todas(Some(t.id)), ..c.clone() });
                    }
                }
            } else {
                columnas.push(c);
            }
        }
        m.columnas = columnas;
    }
    // `sub.*`.
    let mut columnas = Vec::new();
    for c in std::mem::take(&mut m.columnas) {
        match c.expresion {
            Expresion::Todas(Some(x)) if x == id => columnas.extend(salida_de_sub(&c)),
            _ => columnas.push(c),
        }
    }
    m.columnas = columnas;
    for o in &mut m.orden {
        if o.expresion == Expresion::Todas(Some(id)) {
            o.expresion = Expresion::Todas(Some(nuevas[0].id));
        }
    }
    // Filtros de dentro con los de fuera.
    let filtro_dentro = dentro.filtro.clone();
    if !filtro_dentro.elementos.is_empty() {
        if m.filtro.elementos.is_empty() {
            m.filtro = filtro_dentro;
        } else if m.filtro.conector == Conector::Y && !m.filtro.negado {
            if filtro_dentro.conector == Conector::Y && !filtro_dentro.negado {
                m.filtro.elementos.extend(filtro_dentro.elementos);
            } else {
                m.filtro.elementos.push(ElementoFiltro::Grupo(filtro_dentro));
            }
        } else {
            let fuera = std::mem::take(&mut m.filtro);
            m.filtro = GrupoCondiciones {
                conector: Conector::Y,
                negado: false,
                elementos: vec![ElementoFiltro::Grupo(fuera), ElementoFiltro::Grupo(filtro_dentro)],
            };
        }
    }
    // Las cajas, donde estaba la subconsulta.
    let posicion = m.tablas.iter().position(|t| t.id == id).unwrap_or(0);
    m.tablas.remove(posicion);
    for (k, t) in nuevas.into_iter().enumerate() {
        m.tablas.insert(posicion + k, t);
    }
    Ok(())
}

/// Problemas que necesitan el catálogo: columnas de subconsultas que ya no
/// salen (porque se cambió la subconsulta) y que se siguen usando fuera.
/// Se comprueba en todos los niveles.
pub fn problemas_columnas(m: &ModeloConsulta, cat: &Catalogo) -> Vec<String> {
    let mut v = Vec::new();
    for n in m.tablas.iter().filter(|n| n.es_subconsulta()) {
        let salen = columnas_nodo(cat, n);
        let existe = |c: &str| salen.iter().any(|x| x.nombre.eq_ignore_ascii_case(c));
        let mut faltan: Vec<String> = Vec::new();
        for rc in refs(m).into_iter().filter(|rc| rc.nodo == n.id) {
            if !existe(&rc.columna) && !faltan.contains(&rc.columna) {
                faltan.push(rc.columna);
            }
        }
        for u in m.uniones.iter().filter(|u| u.izquierda == n.id || u.derecha == n.id) {
            for p in &u.parejas {
                let c = if u.izquierda == n.id { &p.0 } else { &p.1 };
                if !existe(c) && !faltan.contains(c) {
                    faltan.push(c.clone());
                }
            }
        }
        for c in faltan {
            v.push(format!("La subconsulta {} ya no saca la columna «{c}», que se usa fuera: márquela dentro o quite su uso.", n.alias));
        }
        if let Some(s) = &n.subconsulta {
            for p in problemas_columnas(s, cat) {
                v.push(format!("En la subconsulta {}: {p}", n.alias));
            }
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogo::ejemplo_completo;

    fn col(nodo: IdNodo, c: &str) -> Expresion {
        Expresion::Columna(RefColumna { nodo, columna: c.into() })
    }

    fn salida(e: Expresion, a: Option<Agregado>, alias: Option<&str>) -> ColumnaSalida {
        ColumnaSalida { expresion: e, agregado: a, alias: alias.map(str::to_string), visible: true }
    }

    /// clientes c ⋈ pedidos p ⋈ lineas_pedido l, con nombre, total y cantidad.
    fn tres_tablas() -> (Catalogo, ModeloConsulta, [IdNodo; 3]) {
        let cat = ejemplo_completo::tienda();
        let mut m = ModeloConsulta { agrupacion_automatica: true, ..Default::default() };
        let c = m.anadir_tabla(&cat, RefTabla::new(None, "clientes"), 0.0, 0.0);
        let p = m.anadir_tabla(&cat, RefTabla::new(None, "pedidos"), 300.0, 0.0);
        let l = m.anadir_tabla(&cat, RefTabla::new(None, "lineas_pedido"), 600.0, 0.0);
        assert_eq!(m.uniones.len(), 2);
        m.columnas.push(salida(col(c, "nombre"), None, None));
        m.columnas.push(salida(col(p, "total"), None, None));
        m.columnas.push(salida(col(l, "cantidad"), None, None));
        m.filtro.elementos.push(ElementoFiltro::Condicion(Condicion {
            izquierda: col(p, "estado"),
            agregado: None,
            operador: Operador::Igual,
            valor: ValorFiltro::Texto("pagado".into()),
            desactivada: false,
        }));
        (cat, m, [c, p, l])
    }

    #[test]
    fn subconsulta_genera_tabla_derivada_sangrada() {
        let cat = ejemplo_completo::tienda();
        let mut m = ModeloConsulta { agrupacion_automatica: true, ..Default::default() };
        let s = nueva_subconsulta(&mut m, 0.0, 0.0);
        {
            let dentro = m.nodo_mut(s).unwrap().subconsulta.as_deref_mut().unwrap();
            let p = dentro.anadir_tabla(&cat, RefTabla::new(None, "pedidos"), 0.0, 0.0);
            dentro.columnas.push(salida(col(p, "cliente_id"), None, None));
            dentro.columnas.push(salida(col(p, "total"), Some(Agregado::Sumar), None));
        }
        let c = m.anadir_tabla(&cat, RefTabla::new(None, "clientes"), 300.0, 0.0);
        // La clave foránea se encuentra a través de la subconsulta.
        assert_eq!(m.uniones.len(), 1, "{:?}", m.uniones);
        assert_eq!(m.uniones[0].parejas, vec![("cliente_id".to_string(), "id".to_string())]);
        assert!(m.uniones[0].de_foranea);
        m.columnas.push(salida(col(c, "nombre"), None, None));
        m.columnas.push(salida(col(s, "suma_total"), None, None));
        let sql = generar_sql(&m, Dialecto::Sqlite).unwrap();
        assert_eq!(
            sql,
            "SELECT c.nombre, sub1.suma_total\nFROM (\n    SELECT cliente_id, SUM(total) AS suma_total\n    FROM pedidos\n    GROUP BY cliente_id\n  ) sub1\n  JOIN clientes c ON sub1.cliente_id = c.id"
        );
        // Columnas que se ven desde fuera.
        let cols = columnas_nodo(&cat, m.nodo(s).unwrap());
        assert_eq!(cols.iter().map(|c| c.nombre.as_str()).collect::<Vec<_>>(), ["cliente_id", "suma_total"]);
        assert_eq!(cols[0].origen, Some((RefTabla::new(None, "pedidos"), "cliente_id".into())));
        assert_eq!(cols[1].origen, None);
        // Y vuelta: el SQL se lee con la subconsulta como caja.
        let leido = desde_sql(Dialecto::Sqlite, &sql, Some(&cat)).unwrap();
        assert_eq!(leido.tablas.len(), 2);
        let sub = leido.tablas.iter().find(|n| n.es_subconsulta()).unwrap();
        assert_eq!(sub.alias, "sub1");
        assert!(leido.uniones[0].de_foranea);
        assert_eq!(generar_sql(&leido, Dialecto::Sqlite).unwrap(), sql);
    }

    #[test]
    fn subconsultas_dentro_de_subconsultas() {
        let cat = ejemplo_completo::tienda();
        let sql = "SELECT x.pais, x.n FROM (SELECT y.pais, COUNT(*) AS n FROM (SELECT pais FROM clientes WHERE activo = 1) y GROUP BY y.pais) x WHERE x.n > 3";
        let m = desde_sql(Dialecto::Sqlite, sql, Some(&cat)).unwrap();
        let x = m.en_ruta(&[m.tablas[0].id]).unwrap();
        assert!(x.tablas[0].es_subconsulta());
        let y = m.en_ruta(&[m.tablas[0].id, x.tablas[0].id]).unwrap();
        assert_eq!(y.tablas[0].tabla.nombre, "clientes");
        let g = generar_sql(&m, Dialecto::Sqlite).unwrap();
        assert!(g.contains("        FROM clientes"), "{g}");
        let otra = desde_sql(Dialecto::Sqlite, &g, Some(&cat)).unwrap();
        assert_eq!(generar_sql(&otra, Dialecto::Sqlite).unwrap(), g);
        // Columna sin tabla: la resuelve por las columnas de la subconsulta.
        let m2 = desde_sql(Dialecto::Sqlite, "SELECT nombre, n FROM clientes c JOIN (SELECT cliente_id, COUNT(*) AS n FROM pedidos GROUP BY cliente_id) p ON p.cliente_id = c.id", Some(&cat)).unwrap();
        assert!(matches!(&m2.columnas[1].expresion, Expresion::Columna(rc) if rc.nodo == m2.tablas[1].id));
        assert!(m2.uniones[0].de_foranea);
    }

    #[test]
    fn subconsulta_sin_alias_o_lateral_no_se_representa() {
        assert!(matches!(desde_sql(Dialecto::Postgres, "SELECT * FROM (SELECT 1)", None), Err(Error::NoRepresentable(_)) | Err(Error::Sintaxis { .. })));
        assert!(desde_sql(Dialecto::Postgres, "SELECT * FROM t, LATERAL (SELECT * FROM u WHERE u.a = t.a) x", None).is_err());
    }

    #[test]
    fn sqlserver_no_admite_orden_en_subconsulta_sin_limite() {
        let cat = ejemplo_completo::tienda();
        let mut m = ModeloConsulta { agrupacion_automatica: true, ..Default::default() };
        let s = nueva_subconsulta(&mut m, 0.0, 0.0);
        let dentro = m.nodo_mut(s).unwrap().subconsulta.as_deref_mut().unwrap();
        let p = dentro.anadir_tabla(&cat, RefTabla::new(None, "pedidos"), 0.0, 0.0);
        dentro.orden.push(Orden { expresion: col(p, "total"), agregado: None, descendente: true, nulos_primero: None });
        assert!(generar_sql(&m, Dialecto::SqlServer).is_err());
        assert!(generar_sql(&m, Dialecto::Postgres).is_ok());
        m.nodo_mut(s).unwrap().subconsulta.as_deref_mut().unwrap().limite = Some(5);
        assert!(generar_sql(&m, Dialecto::SqlServer).unwrap().contains("SELECT TOP (5) *"));
    }

    #[test]
    fn subconsulta_vacia_avisa() {
        let mut m = ModeloConsulta::default();
        nueva_subconsulta(&mut m, 0.0, 0.0);
        let e = generar_sql(&m, Dialecto::Sqlite).unwrap_err().to_string();
        assert!(e.contains("En la subconsulta sub1"), "{e}");
        assert!(m.problemas().iter().any(|p| p.starts_with("En la subconsulta sub1")));
    }

    #[test]
    fn agrupar_y_deshacer_conserva_el_resultado() {
        let (cat, m0, [c, p, l]) = tres_tablas();
        let antes = generar_sql(&m0, Dialecto::Postgres).unwrap();
        let mut m = m0.clone();
        let r = agrupar_en_subconsulta(&mut m, &cat, &[p, l]).unwrap();
        assert!(r.aviso.is_none());
        assert_eq!(m.tablas.len(), 2);
        let sub = m.nodo(r.id).unwrap();
        let dentro = sub.subconsulta.as_deref().unwrap();
        assert_eq!(dentro.tablas.len(), 2);
        assert_eq!(dentro.uniones.len(), 1);
        // Sale lo que se usa fuera: total, cantidad, estado (filtro) y
        // cliente_id (unión).
        let nombres: Vec<String> = columnas_nodo(&cat, sub).into_iter().map(|c| c.nombre).collect();
        for n in ["total", "cantidad", "estado", "cliente_id"] {
            assert!(nombres.iter().any(|x| x == n), "{n} en {nombres:?}");
        }
        assert_eq!(m.uniones.len(), 1);
        assert!(m.uniones[0].izquierda == c && m.uniones[0].derecha == r.id || m.uniones[0].derecha == c && m.uniones[0].izquierda == r.id);
        let sql = generar_sql(&m, Dialecto::Postgres).unwrap();
        assert!(sql.contains("FROM clientes c\n  JOIN (\n    SELECT"), "{sql}");
        assert!(sql.contains("WHERE sub1.estado = 'pagado'"), "{sql}");
        assert!(problemas_columnas(&m, &cat).is_empty());
        // Deshacer vuelve a la consulta de antes.
        deshacer_subconsulta(&mut m, &cat, r.id).unwrap();
        assert_eq!(generar_sql(&m, Dialecto::Postgres).unwrap(), antes);
    }

    #[test]
    fn agrupar_todo_con_select_asterisco() {
        let (cat, mut m, [c, p, _]) = tres_tablas();
        m.columnas.clear();
        m.filtro.elementos.clear();
        let r = agrupar_en_subconsulta(&mut m, &cat, &[c, p]).unwrap();
        let cols: Vec<String> = columnas_nodo(&cat, m.nodo(r.id).unwrap()).into_iter().map(|c| c.nombre).collect();
        // Los «id» repetidos salen con el alias delante.
        assert!(cols.contains(&"c_id".to_string()) && cols.contains(&"p_id".to_string()), "{cols:?}");
        assert!(cols.contains(&"email".to_string()));
        let sql = generar_sql(&m, Dialecto::Sqlite).unwrap();
        assert!(sql.starts_with("SELECT *\nFROM (\n"), "{sql}");
        assert!(sql.contains("c.id AS c_id"), "{sql}");
    }

    #[test]
    fn agrupar_con_union_externa_avisa_y_libre_con_alias_se_niega() {
        let (cat, mut m, [_, p, l]) = tres_tablas();
        m.uniones[1].tipo = TipoUnion::Izquierda;
        let r = agrupar_en_subconsulta(&mut m.clone(), &cat, &[l]).unwrap();
        assert!(r.aviso.is_some());
        m.columnas.push(salida(Expresion::Libre("p.total * 2".into()), None, Some("doble")));
        let e = agrupar_en_subconsulta(&mut m, &cat, &[p]).unwrap_err().to_string();
        assert!(e.contains("p.total * 2"), "{e}");
        assert!(usa_alias("\"p\".total", "p"));
        assert!(!usa_alias("np.total", "p"));
        assert!(!usa_alias("total + 1", "p"));
    }

    #[test]
    fn deshacer_se_niega_si_cambiaria_el_resultado() {
        let cat = ejemplo_completo::tienda();
        let sql = "SELECT c.nombre, s.n FROM clientes c JOIN (SELECT cliente_id, COUNT(*) AS n FROM pedidos GROUP BY cliente_id) s ON s.cliente_id = c.id";
        let mut m = desde_sql(Dialecto::Sqlite, sql, Some(&cat)).unwrap();
        let s = m.tablas[1].id;
        assert!(deshacer_subconsulta(&mut m, &cat, s).is_err());
        // Una subconsulta simple con LEFT JOIN y filtro tampoco.
        let sql = "SELECT c.nombre, s.total FROM clientes c LEFT JOIN (SELECT cliente_id, total FROM pedidos WHERE total > 10) s ON s.cliente_id = c.id";
        let mut m = desde_sql(Dialecto::Sqlite, sql, Some(&cat)).unwrap();
        let s = m.tablas[1].id;
        assert!(deshacer_subconsulta(&mut m, &cat, s).is_err());
        // Sin filtro, sí.
        let sql = "SELECT c.nombre, s.total FROM clientes c LEFT JOIN (SELECT cliente_id, total FROM pedidos) s ON s.cliente_id = c.id";
        let mut m = desde_sql(Dialecto::Sqlite, sql, Some(&cat)).unwrap();
        let s = m.tablas[1].id;
        deshacer_subconsulta(&mut m, &cat, s).unwrap();
        assert_eq!(
            generar_sql(&m, Dialecto::Sqlite).unwrap(),
            "SELECT c.nombre, p.total\nFROM clientes c\n  LEFT JOIN pedidos p ON c.id = p.cliente_id"
        );
    }

    #[test]
    fn deshacer_con_alias_repetido_renombra() {
        let cat = ejemplo_completo::tienda();
        let sql = "SELECT c.nombre FROM clientes c JOIN (SELECT c.id FROM clientes c WHERE c.pais = 'ES') s ON s.id = c.id";
        let mut m = desde_sql(Dialecto::Sqlite, sql, Some(&cat)).unwrap();
        let s = m.tablas[1].id;
        deshacer_subconsulta(&mut m, &cat, s).unwrap();
        let g = generar_sql(&m, Dialecto::Sqlite).unwrap();
        assert!(g.contains("JOIN clientes c2 ON c.id = c2.id"), "{g}");
        assert!(g.contains("WHERE c2.pais = 'ES'"), "{g}");
    }

    #[test]
    fn columnas_que_ya_no_salen() {
        let (cat, mut m, [_, p, l]) = tres_tablas();
        let r = agrupar_en_subconsulta(&mut m, &cat, &[p, l]).unwrap();
        m.nodo_mut(r.id).unwrap().subconsulta.as_deref_mut().unwrap().columnas.retain(|c| nombre_salida(c).as_deref() != Some("total"));
        let v = problemas_columnas(&m, &cat);
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].contains("«total»"));
    }

    #[test]
    fn marcas_y_avisos_de_indices() {
        let ix = vec![
            IndiceCat { nombre: "pk".into(), columnas: vec!["id".into()], unico: true, primario: true },
            IndiceCat { nombre: "ix_fecha_estado".into(), columnas: vec!["fecha".into(), "estado".into()], unico: false, primario: false },
        ];
        let id = marca_indice(&ix, "ID");
        assert!(id.encabeza && id.unico && id.primario);
        let estado = marca_indice(&ix, "estado");
        assert!(!estado.encabeza && estado.dentro);
        assert_eq!(marca_indice(&ix, "total"), MarcaIndice::default());

        let (mut cat, m, _) = tres_tablas();
        for t in &mut cat.tablas {
            t.filas_aprox = Some(1_000_000);
        }
        // Sin índices conocidos, nada.
        assert!(avisos_indices(&m, &cat, &|_| None).is_empty());
        // Solo claves primarias: las uniones por FK tienen índice en el lado
        // de la madre; el filtro por estado, no.
        let solo_pk = |_: &RefTabla| Some(vec![IndiceCat { nombre: "pk".into(), columnas: vec!["id".into()], unico: true, primario: true }]);
        let v = avisos_indices(&m, &cat, &solo_pk);
        assert_eq!(v.len(), 1, "{v:?}");
        assert!(v[0].union.is_none() && v[0].columna == "estado");
        // Una unión entre columnas sin índice.
        let mut m2 = m.clone();
        m2.uniones[0].parejas = vec![("pais".into(), "estado".into())];
        let v = avisos_indices(&m2, &cat, &solo_pk);
        assert!(v.iter().any(|a| a.union == Some(0)), "{v:?}");
        // A través de una subconsulta se llega a la tabla real.
        let (cat2, mut m3, [_, p, l]) = tres_tablas();
        let mut cat2 = cat2;
        for t in &mut cat2.tablas {
            t.filas_aprox = Some(1_000_000);
        }
        agrupar_en_subconsulta(&mut m3, &cat2, &[p, l]).unwrap();
        let v = avisos_indices(&m3, &cat2, &solo_pk);
        assert!(v.iter().any(|a| a.columna == "estado"), "{v:?}");
        assert!(!v.iter().any(|a| a.union.is_some()), "{v:?}");
    }

    #[test]
    fn modelo_con_subconsulta_se_guarda_en_la_anotacion() {
        let (cat, mut m, [_, p, l]) = tres_tablas();
        agrupar_en_subconsulta(&mut m, &cat, &[p, l]).unwrap();
        let sql = generar_sql(&m, Dialecto::Postgres).unwrap();
        let anotado = anotar_modelo(&sql, &m);
        assert_eq!(modelo_anotado(&anotado), Some(m.clone()));
        assert_eq!(desde_sql(Dialecto::Postgres, &anotado, Some(&cat)).unwrap(), m);
        // Un modelo antiguo (sin el campo) se sigue leyendo.
        let viejo = r#"{"tablas":[{"id":1,"tabla":{"esquema":null,"nombre":"t"},"alias":"t","x":0.0,"y":0.0}],"uniones":[],"columnas":[],"distintas":false,"filtro":{"conector":"Y","negado":false,"elementos":[]},"agrupar":[],"filtro_grupos":{"conector":"Y","negado":false,"elementos":[]},"orden":[],"limite":null,"desplazamiento":null}"#;
        let m: ModeloConsulta = serde_json::from_str(viejo).unwrap();
        assert!(m.tablas[0].subconsulta.is_none());
    }

    // Regresiones de la revisión.

    fn leer(sql: &str) -> (Catalogo, ModeloConsulta) {
        let cat = ejemplo_completo::tienda();
        let m = desde_sql(Dialecto::Sqlite, sql, Some(&cat)).unwrap();
        (cat, m)
    }

    fn deshecho(sql: &str) -> Result<String> {
        let (cat, mut m) = leer(sql);
        let id = m.tablas.iter().find(|n| n.es_subconsulta()).unwrap().id;
        deshacer_subconsulta(&mut m, &cat, id)?;
        generar_sql(&m, Dialecto::Sqlite)
    }

    #[test]
    fn deshacer_reasigna_los_ids_de_x_asterisco() {
        let g = deshecho("SELECT s.* FROM (SELECT l.* FROM pedidos p JOIN lineas_pedido l ON l.pedido_id = p.id) s").unwrap();
        assert!(g.contains("l.cantidad") && !g.contains("p.total") && !g.contains("p.cliente_id"), "{g}");
        let g = deshecho("SELECT c.nombre, s.total FROM clientes c JOIN (SELECT p.* FROM pedidos p) s ON s.cliente_id = c.id").unwrap();
        assert!(g.contains("p.total") && g.contains("JOIN pedidos p"), "{g}");
    }

    #[test]
    fn deshacer_se_niega_con_union_externa_dentro_unida_fuera() {
        let e = deshecho(
            "SELECT pr.nombre, s.pid FROM productos pr JOIN (SELECT p.id AS pid, l.producto_id FROM pedidos p LEFT JOIN lineas_pedido l ON l.pedido_id = p.id) s ON s.producto_id = pr.id",
        );
        assert!(e.is_err(), "{e:?}");
    }

    #[test]
    fn deshacer_se_niega_si_un_texto_libre_usa_un_alias_renombrado() {
        let e = deshecho(
            "SELECT c.nombre FROM clientes c JOIN (SELECT c.pais FROM clientes c JOIN pedidos p ON p.cliente_id = c.id WHERE length(c.nombre) > 3) s ON s.pais = c.pais",
        );
        assert!(e.unwrap_err().to_string().contains("length(c.nombre)"));
    }

    #[test]
    fn deshacer_con_asterisco_fuera_no_saca_de_mas() {
        let g = deshecho("SELECT * FROM clientes c JOIN (SELECT cliente_id, total FROM pedidos) s ON s.cliente_id = c.id").unwrap();
        assert!(g.starts_with("SELECT c.*, p.cliente_id, p.total\n"), "{g}");
        // Con un alias dentro, el nombre de la columna se conserva.
        let g = deshecho("SELECT s.* FROM (SELECT total AS importe FROM pedidos) s").unwrap();
        assert!(g.starts_with("SELECT total AS importe"), "{g}");
        // Una columna calculada se perdería: no se deshace.
        assert!(deshecho("SELECT * FROM (SELECT total * 2 AS doble FROM pedidos) s").is_err());
    }

    #[test]
    fn el_sangrado_no_toca_los_literales() {
        let cat = ejemplo_completo::tienda();
        for d in [Dialecto::Postgres, Dialecto::Sqlite, Dialecto::SqlServer, Dialecto::MySql] {
            let sql = "SELECT s.id FROM (SELECT x.id FROM (SELECT id FROM clientes WHERE nombre = 'a\nb') x) s";
            let m = desde_sql(d, sql, Some(&cat)).unwrap();
            let g = generar_sql(&m, d).unwrap();
            assert!(g.contains("'a\nb'"), "{d:?}: {g}");
            assert_eq!(generar_sql(&desde_sql(d, &g, Some(&cat)).unwrap(), d).unwrap(), g);
        }
        assert_eq!(sangrar("a\n'x\ny' [p\nq] \"r\"\"\ns\"\nb", "  "), "  a\n  'x\ny' [p\nq] \"r\"\"\ns\"\n  b");
    }

    #[test]
    fn agregado_sin_alias_leido_conserva_el_nombre_del_motor() {
        let cat = ejemplo_completo::tienda();
        let m = desde_sql(Dialecto::Postgres, "SELECT s.cliente_id, s.count FROM (SELECT cliente_id, COUNT(*) FROM pedidos GROUP BY cliente_id) s", Some(&cat)).unwrap();
        let g = generar_sql(&m, Dialecto::Postgres).unwrap();
        assert!(g.contains("COUNT(*) AS count"), "{g}");
        let m = desde_sql(Dialecto::Sqlite, "SELECT s.cliente_id FROM (SELECT cliente_id, COUNT(*) FROM pedidos GROUP BY cliente_id) s", Some(&cat)).unwrap();
        let g = generar_sql(&m, Dialecto::Sqlite).unwrap();
        assert!(g.contains("COUNT(*) AS \"COUNT(*)\""), "{g}");
    }

    #[test]
    fn autounion_por_su_clave_foranea_sigue_marcada() {
        let mut cat = ejemplo_completo::tienda();
        let t = cat.tablas.iter_mut().find(|t| t.tabla.nombre == "clientes").unwrap();
        t.columnas.push(crate::ColumnaCat { nombre: "padrino_id".into(), tipo: "INTEGER".into(), nulable: true, en_clave_primaria: false, comentario: None });
        t.foraneas.push(crate::ForaneaCat { nombre: None, columnas: vec!["padrino_id".into()], destino: RefTabla::new(None, "clientes"), columnas_destino: vec!["id".into()] });
        for sql in ["SELECT a.id FROM clientes a JOIN clientes b ON a.padrino_id = b.id", "SELECT a.id FROM clientes a JOIN clientes b ON b.padrino_id = a.id"] {
            let m = desde_sql(Dialecto::Sqlite, sql, Some(&cat)).unwrap();
            assert!(m.uniones[0].de_foranea, "{sql}");
        }
        // Al añadir la segunda, se propone primero que la nueva sea la hija.
        let mut m = ModeloConsulta::default();
        m.anadir_tabla(&cat, RefTabla::new(None, "clientes"), 0.0, 0.0);
        m.anadir_tabla(&cat, RefTabla::new(None, "clientes"), 0.0, 0.0);
        assert_eq!(m.uniones[0].parejas, vec![("id".to_string(), "padrino_id".to_string())]);
    }

    #[test]
    fn alias_automatico_que_chocaria_lleva_numero() {
        let cat = ejemplo_completo::tienda();
        let mut m = ModeloConsulta { agrupacion_automatica: true, ..Default::default() };
        let s = nueva_subconsulta(&mut m, 0.0, 0.0);
        let dentro = m.nodo_mut(s).unwrap().subconsulta.as_deref_mut().unwrap();
        let p = dentro.anadir_tabla(&cat, RefTabla::new(None, "pedidos"), 0.0, 0.0);
        dentro.columnas.push(salida(col(p, "estado"), None, Some("cuenta")));
        dentro.columnas.push(salida(Expresion::Todas(None), Some(Agregado::Contar), None));
        let g = generar_sql(&m, Dialecto::Postgres).unwrap();
        assert!(g.contains("COUNT(*) AS cuenta_2"), "{g}");
        let cols: Vec<String> = columnas_nodo(&cat, m.nodo(s).unwrap()).into_iter().map(|c| c.nombre).collect();
        assert_eq!(cols, ["cuenta", "cuenta_2"]);
        assert!(m.problemas().is_empty(), "{:?}", m.problemas());
    }

    #[test]
    fn union_manual_entre_columnas() {
        let cat = ejemplo_completo::tienda();
        let mut m = ModeloConsulta { agrupacion_automatica: true, ..Default::default() };
        let c = m.anadir_tabla(&cat, RefTabla::new(None, "clientes"), 0.0, 0.0);
        let pr = m.anadir_tabla(&cat, RefTabla::new(None, "productos"), 300.0, 0.0);
        assert!(m.uniones.is_empty());
        let rc = |nodo, c: &str| RefColumna { nodo, columna: c.into() };
        assert!(m.unir_columnas(&rc(c, "id"), &rc(c, "nombre")).is_err());
        assert_eq!(m.unir_columnas(&rc(c, "nombre"), &rc(pr, "nombre")).unwrap(), 0);
        // Otra pareja en sentido contrario va a la misma unión, orientada.
        assert_eq!(m.unir_columnas(&rc(pr, "id"), &rc(c, "id")).unwrap(), 0);
        assert_eq!(m.uniones[0].parejas, vec![("nombre".to_string(), "nombre".to_string()), ("id".to_string(), "id".to_string())]);
        m.uniones[0].tipo = TipoUnion::Izquierda;
        let g = generar_sql(&m, Dialecto::Sqlite).unwrap();
        assert!(g.contains("LEFT JOIN productos p ON c.nombre = p.nombre AND c.id = p.id"), "{g}");
        assert!(m.problemas().is_empty());
    }
}
