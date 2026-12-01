//! Introspección: bases de datos, esquemas y objetos con todos sus
//! detalles, unificados para los cinco motores.
//!
//! Correspondencias (ver docs/DISENO.md, «Introspección»):
//!
//! | Motor | `base` | `esquema` |
//! |---|---|---|
//! | PostgreSQL | base de datos | esquema |
//! | SQL Server | base de datos | esquema |
//! | MySQL/MariaDB | `None` | base de datos («schema») |
//! | SQLite | `None` | base adjunta (`main`, `temp`, …) |

use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

use crate::valor::TipoLogico;

/// Tipo de objeto del árbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum TipoObjeto {
    Tabla,
    Vista,
    VistaMaterializada,
    TablaExterna,
    Procedimiento,
    Funcion,
    Disparador,
    Secuencia,
    Indice,
    /// Tipos del usuario (enumerados, compuestos, dominios).
    Tipo,
    /// Extensiones (PostgreSQL).
    Extension,
    /// Eventos programados (MySQL, MariaDB).
    Evento,
    /// Sinónimos (SQL Server).
    Sinonimo,
}

impl TipoObjeto {
    /// Nombre en plural para las carpetas del árbol.
    pub fn plural(self) -> &'static str {
        match self {
            TipoObjeto::Tabla => "Tablas",
            TipoObjeto::Vista => "Vistas",
            TipoObjeto::VistaMaterializada => "Vistas materializadas",
            TipoObjeto::TablaExterna => "Tablas externas",
            TipoObjeto::Procedimiento => "Procedimientos",
            TipoObjeto::Funcion => "Funciones",
            TipoObjeto::Disparador => "Disparadores",
            TipoObjeto::Secuencia => "Secuencias",
            TipoObjeto::Indice => "Índices",
            TipoObjeto::Tipo => "Tipos",
            TipoObjeto::Extension => "Extensiones",
            TipoObjeto::Evento => "Eventos",
            TipoObjeto::Sinonimo => "Sinónimos",
        }
    }

    /// ¿Tiene filas que se pueden ver en la pestaña de datos?
    pub fn tiene_filas(self) -> bool {
        matches!(self, TipoObjeto::Tabla | TipoObjeto::Vista | TipoObjeto::VistaMaterializada | TipoObjeto::TablaExterna)
    }
}

/// Referencia completa a un objeto.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RefObjeto {
    pub base: Option<String>,
    pub esquema: Option<String>,
    pub nombre: String,
    pub tipo: TipoObjeto,
}

impl RefObjeto {
    /// Referencia del asistente SQL, con la base: su `sql()` da
    /// `CONTABILIDAD.dbo.Pedidos` en SQL Server (ver
    /// [`dbcontroler_sql::Dialecto::calificado_en_base`]). Es la forma de
    /// escribir en SQL cualquier objeto que se ha elegido en el árbol, para
    /// que nunca se confunda con otro del mismo nombre de la base activa.
    pub fn ref_tabla(&self) -> dbcontroler_sql::RefTabla {
        dbcontroler_sql::RefTabla { base: self.base.clone(), esquema: self.esquema.clone(), nombre: self.nombre.clone() }
    }

    /// Nombre calificado y citado para el dialecto (con la base en SQL Server).
    pub fn sql(&self, dialecto: dbcontroler_sql::Dialecto) -> String {
        self.ref_tabla().sql(dialecto)
    }

    /// Base en la que hay que trabajar con el objeto (la que se pide a la
    /// sesión antes de ejecutar su SQL): la base en SQL Server y
    /// PostgreSQL, el esquema en MySQL y MariaDB (la base es el esquema) y
    /// ninguna en SQLite (las bases adjuntas se escriben en el nombre).
    pub fn base_de_trabajo(&self, motor: crate::Motor) -> Option<String> {
        match motor {
            crate::Motor::MySql | crate::Motor::MariaDb => self.esquema.clone().or_else(|| self.base.clone()),
            crate::Motor::Sqlite => None,
            crate::Motor::Postgres | crate::Motor::SqlServer => self.base.clone(),
        }
    }
}

impl InfoServidor {
    /// Base en la que está la sesión, con el mismo criterio que
    /// [`RefObjeto::base_de_trabajo`]: en MySQL y MariaDB, la base actual
    /// (`DATABASE()`, que se guarda en `esquema_actual`); en SQLite, ninguna.
    pub fn base_de_trabajo(&self) -> Option<String> {
        match self.motor {
            crate::Motor::MySql | crate::Motor::MariaDb => self.esquema_actual.clone(),
            crate::Motor::Sqlite => None,
            crate::Motor::Postgres | crate::Motor::SqlServer => self.base_actual.clone(),
        }
    }
}

impl Ambito {
    /// Ámbito con el que una sesión pasa a trabajar en `base` (ver
    /// [`RefObjeto::base_de_trabajo`]): `USE` en SQL Server, MySQL y
    /// MariaDB; otra conexión en PostgreSQL.
    pub fn de_trabajo(motor: crate::Motor, base: &str) -> Option<Ambito> {
        match motor {
            crate::Motor::MySql | crate::Motor::MariaDb => Some(Ambito::Esquema { base: None, esquema: base.to_string() }),
            crate::Motor::Sqlite => None,
            crate::Motor::Postgres | crate::Motor::SqlServer => Some(Ambito::Base(base.to_string())),
        }
    }
}

/// Ámbito de una consulta de introspección.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Ambito {
    /// Todo lo visible desde la conexión.
    Servidor,
    Base(String),
    Esquema { base: Option<String>, esquema: String },
}

/// Base de datos.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseDatos {
    pub nombre: String,
    pub propietario: Option<String>,
    pub codificacion: Option<String>,
    pub intercalacion: Option<String>,
    pub tamano_bytes: Option<u64>,
    pub es_sistema: bool,
    /// Se puede conectar (PostgreSQL: `datallowconn`, permisos).
    pub accesible: bool,
}

/// Esquema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Esquema {
    pub base: Option<String>,
    pub nombre: String,
    pub propietario: Option<String>,
    pub es_sistema: bool,
    pub tamano_bytes: Option<u64>,
}

/// Objeto en la lista del árbol (datos baratos de obtener).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjetoResumen {
    pub objeto: RefObjeto,
    pub comentario: Option<String>,
    /// Estimación de las estadísticas (`reltuples`, `TABLE_ROWS`,
    /// `sys.partitions`; en SQLite, `sqlite_stat1` si existe).
    pub filas_aprox: Option<u64>,
    /// Datos + índices.
    pub tamano_bytes: Option<u64>,
    pub creado: Option<NaiveDateTime>,
    pub modificado: Option<NaiveDateTime>,
    /// Para índices y disparadores: la tabla a la que pertenecen.
    pub tabla: Option<String>,
}

/// Columna de una tabla o vista.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnaTabla {
    /// Posición (1 = primera).
    pub posicion: u32,
    pub nombre: String,
    /// Tipo completo como lo escribiría el servidor (`varchar(80)`).
    pub tipo_servidor: String,
    pub tipo: TipoLogico,
    pub nulable: bool,
    pub defecto: Option<String>,
    pub autoincremento: bool,
    /// Expresión si es generada.
    pub generada: Option<String>,
    pub comentario: Option<String>,
    pub intercalacion: Option<String>,
    pub longitud: Option<u32>,
    pub precision: Option<u8>,
    pub escala: Option<u8>,
}

/// Clave primaria.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClavePrimaria {
    pub nombre: Option<String>,
    pub columnas: Vec<String>,
}

/// Clave foránea.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaveForanea {
    pub nombre: Option<String>,
    /// Tabla que tiene la clave.
    pub tabla: RefObjeto,
    pub columnas: Vec<String>,
    pub destino: RefObjeto,
    pub columnas_destino: Vec<String>,
    /// `CASCADE`, `SET NULL`… tal como los da el servidor.
    pub al_borrar: Option<String>,
    pub al_actualizar: Option<String>,
}

/// Columna o expresión de un índice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnaIndice {
    /// Nombre de columna o expresión.
    pub expresion: String,
    pub descendente: bool,
}

/// Índice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Indice {
    pub nombre: String,
    pub columnas: Vec<ColumnaIndice>,
    /// Columnas incluidas (`INCLUDE`).
    pub incluidas: Vec<String>,
    pub unico: bool,
    pub primario: bool,
    pub metodo: Option<String>,
    pub condicion: Option<String>,
    pub tamano_bytes: Option<u64>,
}

/// Tipo de restricción (las claves van aparte).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TipoRestriccion {
    Unica,
    Comprobacion,
    Exclusion,
}

/// Restricción UNIQUE, CHECK o EXCLUDE.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restriccion {
    pub nombre: Option<String>,
    pub tipo: TipoRestriccion,
    pub columnas: Vec<String>,
    pub expresion: Option<String>,
}

/// Disparador.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disparador {
    pub nombre: String,
    pub tabla: String,
    /// `BEFORE`, `AFTER`, `INSTEAD OF`.
    pub momento: String,
    /// `INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`.
    pub eventos: Vec<String>,
    pub por_fila: bool,
    pub activo: bool,
    pub definicion: Option<String>,
}

/// Detalle completo de una tabla o vista (pestaña «Estructura»).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetalleTabla {
    pub resumen: ObjetoResumen,
    pub columnas: Vec<ColumnaTabla>,
    pub clave_primaria: Option<ClavePrimaria>,
    pub foraneas: Vec<ClaveForanea>,
    /// Claves foráneas de otras tablas que apuntan a esta.
    pub referenciada_por: Vec<ClaveForanea>,
    pub indices: Vec<Indice>,
    pub restricciones: Vec<Restriccion>,
    pub disparadores: Vec<Disparador>,
    /// Definición si es una vista.
    pub definicion_vista: Option<String>,
    /// Opciones propias (`ENGINE`, `ROW_FORMAT`, `WITHOUT ROWID`,
    /// `fillfactor`, particiones…).
    pub opciones: Vec<(String, String)>,
}

impl DetalleTabla {
    /// Columnas que identifican una fila para editarla: la clave primaria
    /// o, si no hay, la primera restricción única con todas sus columnas
    /// no nulas. En SQLite, `rowid` si la tabla no es `WITHOUT ROWID`.
    pub fn clave_de_fila(&self) -> Option<Vec<String>> {
        if let Some(pk) = &self.clave_primaria
            && !pk.columnas.is_empty()
        {
            return Some(pk.columnas.clone());
        }
        let no_nula = |c: &String| self.columnas.iter().any(|x| &x.nombre == c && !x.nulable);
        let unicas = self.restricciones.iter().filter(|r| r.tipo == TipoRestriccion::Unica).map(|r| &r.columnas);
        for cols in unicas {
            if !cols.is_empty() && cols.iter().all(no_nula) {
                return Some(cols.clone());
            }
        }
        for i in self.indices.iter().filter(|i| i.unico && i.condicion.is_none()) {
            let cols: Vec<String> = i.columnas.iter().map(|c| c.expresion.clone()).collect();
            if !cols.is_empty() && cols.iter().all(no_nula) {
                return Some(cols);
            }
        }
        if self.opciones.iter().any(|(k, v)| k == "rowid" && v == "sí") {
            return Some(vec!["rowid".into()]);
        }
        None
    }
}

/// Parámetro de una rutina.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParametroRutina {
    pub nombre: Option<String>,
    pub tipo: String,
    /// `IN`, `OUT`, `INOUT`.
    pub modo: String,
    pub defecto: Option<String>,
}

/// Procedimiento o función.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetalleRutina {
    pub objeto: RefObjeto,
    pub parametros: Vec<ParametroRutina>,
    pub retorno: Option<String>,
    pub lenguaje: Option<String>,
    pub determinista: Option<bool>,
    pub definicion: Option<String>,
    pub comentario: Option<String>,
}

/// Secuencia.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetalleSecuencia {
    pub objeto: RefObjeto,
    pub tipo: Option<String>,
    pub ultimo: Option<i64>,
    pub inicio: i64,
    pub incremento: i64,
    pub minimo: Option<i64>,
    pub maximo: Option<i64>,
    pub ciclica: bool,
    /// Columna que la usa (`SERIAL`/`IDENTITY`).
    pub propietaria: Option<String>,
}

/// Información del servidor tras conectar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoServidor {
    pub motor: crate::Motor,
    /// Texto completo (`PostgreSQL 17.2 on x86_64-pc-linux-gnu…`).
    pub version_texto: String,
    /// (mayor, menor) para decidir qué consultas de introspección usar.
    pub version: (u32, u32),
    pub usuario: String,
    pub base_actual: Option<String>,
    pub esquema_actual: Option<String>,
    /// Identificador de la sesión en el servidor (pid, connection id,
    /// spid) para cancelar y para mostrarlo.
    pub id_sesion: Option<String>,
    /// Zona horaria de la sesión.
    pub zona_horaria: Option<String>,
    /// La sesión es de solo lectura en el servidor (réplica,
    /// `default_transaction_read_only`).
    pub solo_lectura: bool,
    /// ¿Va cifrada la conexión con el servidor? (`None` si no aplica, como
    /// en SQLite, o si el servidor no lo dice). Que esté verificado depende
    /// del modo TLS del perfil.
    #[serde(default)]
    pub cifrada: Option<bool>,
    /// Va sin cifrar porque el servidor solo ofrece un TLS que DBcontroler
    /// rechaza (TLS 1.0 o 1.1, cifrados obsoletos) y el modo TLS era
    /// «preferido»: «sin cifrar (el servidor solo ofrece un cifrado
    /// antiguo)», ver [`crate::tls::MARCA_CIFRADO_ANTIGUO`].
    #[serde(default)]
    pub cifrado_antiguo: bool,
}

/// Convierte detalles de tablas al catálogo del asistente.
pub fn a_catalogo(
    dialecto: dbcontroler_sql::Dialecto,
    esquema_por_defecto: Option<String>,
    esquemas: &[Esquema],
    tablas: &[DetalleTabla],
    rutinas: &[DetalleRutina],
) -> dbcontroler_sql::Catalogo {
    use dbcontroler_sql::{ColumnaCat, ForaneaCat, RefTabla, TablaCat, TipoTablaCat};
    let base = tablas.iter().find_map(|t| t.resumen.objeto.base.clone());
    let tablas = tablas
        .iter()
        .filter_map(|t| {
            let tipo = match t.resumen.objeto.tipo {
                TipoObjeto::Tabla => TipoTablaCat::Tabla,
                TipoObjeto::Vista => TipoTablaCat::Vista,
                TipoObjeto::VistaMaterializada => TipoTablaCat::VistaMaterializada,
                TipoObjeto::TablaExterna => TipoTablaCat::TablaExterna,
                _ => return None,
            };
            let pk = t.clave_primaria.as_ref().map(|p| p.columnas.as_slice()).unwrap_or(&[]);
            Some(TablaCat {
                // La base va en el catálogo, no en cada tabla.
                tabla: t.resumen.objeto.ref_tabla().sin_base(),
                tipo,
                columnas: t
                    .columnas
                    .iter()
                    .map(|c| ColumnaCat {
                        nombre: c.nombre.clone(),
                        tipo: c.tipo_servidor.clone(),
                        nulable: c.nulable,
                        en_clave_primaria: pk.contains(&c.nombre),
                        comentario: c.comentario.clone(),
                    })
                    .collect(),
                foraneas: t
                    .foraneas
                    .iter()
                    .map(|f| ForaneaCat {
                        nombre: f.nombre.clone(),
                        columnas: f.columnas.clone(),
                        destino: RefTabla::new(f.destino.esquema.as_deref(), &f.destino.nombre),
                        columnas_destino: f.columnas_destino.clone(),
                    })
                    .collect(),
                filas_aprox: t.resumen.filas_aprox,
                comentario: t.resumen.comentario.clone(),
            })
        })
        .collect();
    let rutinas = rutinas
        .iter()
        .map(|r| dbcontroler_sql::catalogo::RutinaCat {
            esquema: r.objeto.esquema.clone(),
            nombre: r.objeto.nombre.clone(),
            es_funcion: r.objeto.tipo == TipoObjeto::Funcion,
            firma: format!(
                "({})",
                r.parametros
                    .iter()
                    .map(|p| match &p.nombre {
                        Some(n) => format!("{n} {}", p.tipo),
                        None => p.tipo.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        })
        .collect();
    dbcontroler_sql::Catalogo {
        dialecto,
        base,
        ruta_busqueda: Vec::new(),
        esquema_por_defecto,
        esquemas: esquemas.iter().map(|e| e.nombre.clone()).collect(),
        tablas,
        rutinas,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columna(nombre: &str, nulable: bool) -> ColumnaTabla {
        ColumnaTabla {
            posicion: 1,
            nombre: nombre.into(),
            tipo_servidor: "int".into(),
            tipo: TipoLogico::Entero,
            nulable,
            defecto: None,
            autoincremento: false,
            generada: None,
            comentario: None,
            intercalacion: None,
            longitud: None,
            precision: None,
            escala: None,
        }
    }

    fn detalle() -> DetalleTabla {
        let objeto = RefObjeto { base: None, esquema: Some("public".into()), nombre: "libros".into(), tipo: TipoObjeto::Tabla };
        DetalleTabla {
            resumen: ObjetoResumen {
                objeto,
                comentario: None,
                filas_aprox: Some(3),
                tamano_bytes: None,
                creado: None,
                modificado: None,
                tabla: None,
            },
            columnas: vec![columna("id", true), columna("isbn", false)],
            clave_primaria: None,
            foraneas: vec![],
            referenciada_por: vec![],
            indices: vec![],
            restricciones: vec![],
            disparadores: vec![],
            definicion_vista: None,
            opciones: vec![],
        }
    }

    #[test]
    fn clave_de_fila_por_prioridad() {
        let mut d = detalle();
        assert_eq!(d.clave_de_fila(), None);
        d.opciones.push(("rowid".into(), "sí".into()));
        assert_eq!(d.clave_de_fila(), Some(vec!["rowid".into()]));
        d.indices.push(Indice {
            nombre: "u".into(),
            columnas: vec![ColumnaIndice { expresion: "isbn".into(), descendente: false }],
            incluidas: vec![],
            unico: true,
            primario: false,
            metodo: None,
            condicion: None,
            tamano_bytes: None,
        });
        assert_eq!(d.clave_de_fila(), Some(vec!["isbn".into()]));
        d.restricciones.push(Restriccion { nombre: None, tipo: TipoRestriccion::Unica, columnas: vec!["id".into()], expresion: None });
        // «id» es nulable: no sirve.
        assert_eq!(d.clave_de_fila(), Some(vec!["isbn".into()]));
        d.clave_primaria = Some(ClavePrimaria { nombre: None, columnas: vec!["id".into()] });
        assert_eq!(d.clave_de_fila(), Some(vec!["id".into()]));
        let c = a_catalogo(dbcontroler_sql::Dialecto::Postgres, Some("public".into()), &[], &[d], &[]);
        assert_eq!(c.tablas[0].clave_primaria(), vec!["id"]);
        assert_eq!(c.tablas[0].filas_aprox, Some(3));
    }
}
