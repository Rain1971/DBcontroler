//! Foto del esquema que usa el asistente. Es deliberadamente más simple que
//! la introspección del motor: solo lo necesario para completar, validar,
//! sugerir uniones y construir consultas.
//!
//! `dbcontroler-motor` la construye (`Sesion::catalogo`) y la interfaz la
//! guarda en un `Arc` por conexión; se renueva al refrescar el árbol.

use serde::{Deserialize, Serialize};

use crate::Dialecto;

/// Referencia a una tabla o vista: base, esquema y nombre.
///
/// La base solo se escribe en el SQL de SQL Server (`base.esquema.tabla`):
/// en MySQL y MariaDB la base es el esquema, en PostgreSQL una base
/// distinta de la de la sesión exige otra conexión y en SQLite las bases
/// adjuntas son esquemas. Quien ejecuta el SQL de un objeto de otra base
/// en PostgreSQL debe pedir esa base a la sesión (`Peticion::base`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RefTabla {
    /// Base de datos a la que pertenece (SQL Server y PostgreSQL), si se
    /// conoce. `None` = la base de la sesión.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Esquema (PostgreSQL, SQL Server) o base de datos (MySQL, MariaDB).
    /// `None` en SQLite o cuando es el esquema por defecto.
    pub esquema: Option<String>,
    pub nombre: String,
}

impl RefTabla {
    pub fn new(esquema: Option<&str>, nombre: &str) -> Self {
        RefTabla { base: None, esquema: esquema.map(str::to_string), nombre: nombre.to_string() }
    }

    /// Referencia con la base a la que pertenece.
    pub fn en_base(base: Option<&str>, esquema: Option<&str>, nombre: &str) -> Self {
        RefTabla { base: base.map(str::to_string), esquema: esquema.map(str::to_string), nombre: nombre.to_string() }
    }

    /// La misma referencia sin la base (para el SQL que se guarda en un
    /// archivo y se ejecuta después en cualquier base, o para los
    /// procedimientos de SQL Server que solo aceptan `esquema.objeto`).
    pub fn sin_base(&self) -> RefTabla {
        RefTabla { base: None, esquema: self.esquema.clone(), nombre: self.nombre.clone() }
    }

    /// Nombre calificado y citado para el dialecto: en SQL Server, con la
    /// base si se conoce (`CONTABILIDAD.dbo.Pedidos`).
    pub fn sql(&self, dialecto: Dialecto) -> String {
        dialecto.calificado_en_base(self.base.as_deref(), self.esquema.as_deref(), &self.nombre)
    }

    /// Nombre para mostrar: `base.esquema.nombre` con las partes que haya,
    /// sin citar.
    pub fn completo(&self) -> String {
        [self.base.as_deref(), self.esquema.as_deref(), Some(self.nombre.as_str())].into_iter().flatten().collect::<Vec<_>>().join(".")
    }
}

/// Tipo de objeto con filas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TipoTablaCat {
    Tabla,
    Vista,
    VistaMaterializada,
    TablaExterna,
}

/// Columna del catálogo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnaCat {
    pub nombre: String,
    /// Tipo tal como lo da el servidor (`varchar(80)`, `int4`…).
    pub tipo: String,
    pub nulable: bool,
    pub en_clave_primaria: bool,
    pub comentario: Option<String>,
}

/// Clave foránea: columnas de esta tabla → columnas de `destino`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForaneaCat {
    pub nombre: Option<String>,
    pub columnas: Vec<String>,
    pub destino: RefTabla,
    pub columnas_destino: Vec<String>,
}

/// Tabla o vista del catálogo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TablaCat {
    pub tabla: RefTabla,
    pub tipo: TipoTablaCat,
    pub columnas: Vec<ColumnaCat>,
    pub foraneas: Vec<ForaneaCat>,
    /// Número aproximado de filas (estadísticas del servidor), si se sabe.
    pub filas_aprox: Option<u64>,
    pub comentario: Option<String>,
}

impl TablaCat {
    /// Columna por nombre (sin distinguir mayúsculas salvo que coincida
    /// exactamente otra).
    pub fn columna(&self, nombre: &str) -> Option<&ColumnaCat> {
        self.columnas
            .iter()
            .find(|c| c.nombre == nombre)
            .or_else(|| self.columnas.iter().find(|c| c.nombre.eq_ignore_ascii_case(nombre)))
    }

    /// Columnas de la clave primaria, en orden.
    pub fn clave_primaria(&self) -> Vec<&str> {
        self.columnas.iter().filter(|c| c.en_clave_primaria).map(|c| c.nombre.as_str()).collect()
    }
}

/// Rutina conocida (para completar `CALL`/`EXEC` y funciones del usuario).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RutinaCat {
    pub esquema: Option<String>,
    pub nombre: String,
    pub es_funcion: bool,
    /// Firma legible: `(cliente_id int, desde date)`.
    pub firma: String,
}

/// Catálogo completo de una conexión.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Catalogo {
    pub dialecto: Dialecto,
    /// Base de datos de la que se ha leído (SQL Server y PostgreSQL; la
    /// base actual en MySQL y MariaDB). Un nombre con tres partes de otra
    /// base no se resuelve con este catálogo.
    #[serde(default)]
    pub base: Option<String>,
    /// Esquema que se usa cuando una tabla no lo indica (`public`, `dbo`,
    /// la base actual de MySQL o `main` en SQLite).
    pub esquema_por_defecto: Option<String>,
    /// Esquemas en los que el servidor busca un nombre sin calificar, en
    /// orden: el `search_path` de PostgreSQL, el esquema del usuario y
    /// `dbo` en SQL Server, la base actual en MySQL. Vacía = solo
    /// `esquema_por_defecto`.
    #[serde(default)]
    pub ruta_busqueda: Vec<String>,
    /// Todos los esquemas visibles (aunque no tengan tablas).
    pub esquemas: Vec<String>,
    pub tablas: Vec<TablaCat>,
    pub rutinas: Vec<RutinaCat>,
}

impl Catalogo {
    /// Catálogo vacío (sin conexión o mientras carga).
    pub fn vacio(dialecto: Dialecto) -> Self {
        Catalogo {
            dialecto,
            base: None,
            esquema_por_defecto: None,
            ruta_busqueda: Vec::new(),
            esquemas: Vec::new(),
            tablas: Vec::new(),
            rutinas: Vec::new(),
        }
    }

    /// ¿`base` es la base de este catálogo? En MySQL, MariaDB y SQLite no
    /// hay nombres de tres partes: siempre sí.
    pub fn es_su_base(&self, base: &str) -> bool {
        match self.dialecto {
            Dialecto::SqlServer | Dialecto::Postgres => self.base.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(base)),
            _ => true,
        }
    }

    /// Como [`Catalogo::tabla`], pero con la base del nombre (`base.esquema.tabla`):
    /// si es de otra base, `None` (este catálogo no la conoce).
    pub fn tabla_en(&self, base: Option<&str>, esquema: Option<&str>, nombre: &str) -> Option<&TablaCat> {
        if let Some(b) = base
            && !self.es_su_base(b)
        {
            return None;
        }
        self.tabla(esquema, nombre)
    }

    /// Esquemas en los que el servidor busca un nombre sin calificar.
    pub fn ruta(&self) -> Vec<&str> {
        if self.ruta_busqueda.is_empty() {
            self.esquema_por_defecto.iter().map(String::as_str).collect()
        } else {
            self.ruta_busqueda.iter().map(String::as_str).collect()
        }
    }

    /// Busca una tabla. Sin esquema, prueba primero el esquema por defecto y
    /// después cualquier esquema si el nombre es único. Compara primero
    /// exacto y después sin distinguir mayúsculas.
    pub fn tabla(&self, esquema: Option<&str>, nombre: &str) -> Option<&TablaCat> {
        let coincide = |t: &&TablaCat, exacto: bool| {
            let n = if exacto { t.tabla.nombre == nombre } else { t.tabla.nombre.eq_ignore_ascii_case(nombre) };
            n && match esquema {
                Some(e) => t.tabla.esquema.as_deref().is_some_and(|x| if exacto { x == e } else { x.eq_ignore_ascii_case(e) }),
                None => true,
            }
        };
        for exacto in [true, false] {
            let candidatas: Vec<&TablaCat> = self.tablas.iter().filter(|t| coincide(t, exacto)).collect();
            if candidatas.len() == 1 {
                return Some(candidatas[0]);
            }
            if candidatas.len() > 1 && esquema.is_none() {
                if let Some(t) = candidatas.iter().find(|t| t.tabla.esquema == self.esquema_por_defecto) {
                    return Some(t);
                }
            }
        }
        None
    }

    /// Claves foráneas que unen `a` y `b` en cualquier sentido. Devuelve
    /// `(origen, foránea)` donde `origen` es la tabla que tiene la foránea.
    pub fn foraneas_entre<'a>(&'a self, a: &RefTabla, b: &RefTabla) -> Vec<(&'a RefTabla, &'a ForaneaCat)> {
        let mut r = Vec::new();
        for t in &self.tablas {
            if &t.tabla != a && &t.tabla != b {
                continue;
            }
            let otra = if &t.tabla == a { b } else { a };
            for f in &t.foraneas {
                if &f.destino == otra {
                    r.push((&t.tabla, f));
                }
            }
        }
        r
    }
}

#[cfg(test)]
pub(crate) mod ejemplo {
    //! Catálogo de una tienda de ejemplo para las pruebas.
    use super::*;

    fn col(nombre: &str, tipo: &str, pk: bool) -> ColumnaCat {
        ColumnaCat { nombre: nombre.into(), tipo: tipo.into(), nulable: !pk, en_clave_primaria: pk, comentario: None }
    }

    pub fn tienda() -> Catalogo {
        let clientes = RefTabla::new(Some("public"), "clientes");
        let pedidos = RefTabla::new(Some("public"), "pedidos");
        Catalogo {
            dialecto: Dialecto::Postgres,
            base: Some("tienda".into()),
            ruta_busqueda: vec![],
            esquema_por_defecto: Some("public".into()),
            esquemas: vec!["public".into()],
            tablas: vec![
                TablaCat {
                    tabla: clientes.clone(),
                    tipo: TipoTablaCat::Tabla,
                    columnas: vec![col("id", "int4", true), col("nombre", "text", false), col("pais", "text", false)],
                    foraneas: vec![],
                    filas_aprox: Some(1_200),
                    comentario: None,
                },
                TablaCat {
                    tabla: pedidos,
                    tipo: TipoTablaCat::Tabla,
                    columnas: vec![col("id", "int4", true), col("cliente_id", "int4", false), col("total", "numeric", false)],
                    foraneas: vec![ForaneaCat {
                        nombre: Some("pedidos_cliente_fk".into()),
                        columnas: vec!["cliente_id".into()],
                        destino: clientes,
                        columnas_destino: vec!["id".into()],
                    }],
                    filas_aprox: Some(2_500_000),
                    comentario: None,
                },
            ],
            rutinas: vec![],
        }
    }
}

#[cfg(test)]
pub(crate) mod ejemplo_completo {
    //! Tienda más completa (SQLite) para las pruebas del asistente y de la
    //! explicación: clientes, pedidos, líneas, productos y categorías.
    use super::*;

    fn col(nombre: &str, tipo: &str, nulable: bool, pk: bool, comentario: Option<&str>) -> ColumnaCat {
        ColumnaCat { nombre: nombre.into(), tipo: tipo.into(), nulable, en_clave_primaria: pk, comentario: comentario.map(str::to_string) }
    }

    fn fk(c: &str, destino: &str) -> ForaneaCat {
        ForaneaCat { nombre: None, columnas: vec![c.into()], destino: RefTabla::new(None, destino), columnas_destino: vec!["id".into()] }
    }

    fn tabla(nombre: &str, columnas: Vec<ColumnaCat>, foraneas: Vec<ForaneaCat>, filas: u64, comentario: Option<&str>) -> TablaCat {
        TablaCat {
            tabla: RefTabla::new(None, nombre),
            tipo: TipoTablaCat::Tabla,
            columnas,
            foraneas,
            filas_aprox: Some(filas),
            comentario: comentario.map(str::to_string),
        }
    }

    pub fn tienda() -> Catalogo {
        Catalogo {
            dialecto: Dialecto::Sqlite,
            base: None,
            ruta_busqueda: vec![],
            esquema_por_defecto: None,
            esquemas: vec![],
            tablas: vec![
                tabla(
                    "clientes",
                    vec![
                        col("id", "INTEGER", false, true, None),
                        col("nombre", "TEXT", false, false, None),
                        col("email", "TEXT", true, false, Some("Correo electrónico")),
                        col("pais", "TEXT", true, false, None),
                        col("activo", "BOOLEAN", false, false, None),
                        col("fecha_alta", "DATE", false, false, None),
                    ],
                    vec![],
                    1_200,
                    None,
                ),
                tabla(
                    "pedidos",
                    vec![
                        col("id", "INTEGER", false, true, None),
                        col("cliente_id", "INTEGER", true, false, None),
                        col("fecha", "TIMESTAMP", false, false, None),
                        col("total", "NUMERIC(10,2)", false, false, Some("Importe total en euros")),
                        col("estado", "TEXT", false, false, None),
                    ],
                    vec![fk("cliente_id", "clientes")],
                    25_000,
                    None,
                ),
                tabla(
                    "lineas_pedido",
                    vec![
                        col("id", "INTEGER", false, true, None),
                        col("pedido_id", "INTEGER", false, false, None),
                        col("producto_id", "INTEGER", false, false, None),
                        col("cantidad", "INTEGER", false, false, None),
                        col("precio", "NUMERIC(10,2)", false, false, None),
                    ],
                    vec![fk("pedido_id", "pedidos"), fk("producto_id", "productos")],
                    80_000,
                    None,
                ),
                tabla(
                    "productos",
                    vec![
                        col("id", "INTEGER", false, true, None),
                        col("nombre", "TEXT", false, false, None),
                        col("precio", "NUMERIC(10,2)", false, false, None),
                        col("categoria_id", "INTEGER", true, false, None),
                    ],
                    vec![fk("categoria_id", "categorias")],
                    300,
                    Some("Artículos que se venden"),
                ),
                tabla(
                    "categorias",
                    vec![col("id", "INTEGER", false, true, None), col("nombre", "TEXT", false, false, None)],
                    vec![],
                    12,
                    None,
                ),
            ],
            rutinas: vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busca_tablas_y_foraneas() {
        let c = ejemplo::tienda();
        assert!(c.tabla(None, "Clientes").is_some());
        assert!(c.tabla(Some("otro"), "clientes").is_none());
        let p = c.tabla(None, "pedidos").unwrap();
        assert_eq!(p.clave_primaria(), vec!["id"]);
        let f = c.foraneas_entre(&RefTabla::new(Some("public"), "clientes"), &p.tabla);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].1.columnas, vec!["cliente_id"]);
    }
}
