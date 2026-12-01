//! Generación de DDL para el diseñador de tablas: CREATE TABLE y ALTER
//! TABLE por dialecto, a partir de una definición o de la diferencia entre
//! dos definiciones.
//!
//! El diseñador edita una [`DefinicionTabla`]; al pulsar «Revisar cambios»
//! se llama a [`alterar_tabla`] con la definición original y la nueva y se
//! muestra el script, que se ejecuta en una transacción donde el DDL es
//! transaccional (PostgreSQL, SQLite, SQL Server).

use serde::{Deserialize, Serialize};

use crate::{Dialecto, Error, RefTabla, Result};

/// Tipo genérico de columna. El diseñador ofrece estos y los traduce al
/// dialecto; `Nativo` deja escribir cualquier tipo del servidor.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TipoColumna {
    Booleano,
    Entero16,
    Entero32,
    Entero64,
    Decimal { precision: u8, escala: u8 },
    Real32,
    Real64,
    Texto { longitud: Option<u32> },
    TextoFijo { longitud: u32 },
    TextoLargo,
    Binario { longitud: Option<u32> },
    Fecha,
    Hora,
    FechaHora,
    FechaHoraZona,
    Uuid,
    Json,
    /// Tipo tal cual del servidor (`geometry`, `int4range`, `money`…).
    Nativo(String),
}

impl TipoColumna {
    /// Nombre del tipo en el dialecto.
    pub fn sql(&self, dialecto: Dialecto) -> String {
        use Dialecto::*;
        use TipoColumna as T;
        let d = dialecto;
        match self {
            T::Booleano => match d {
                MySql | MariaDb => "tinyint(1)",
                Postgres => "boolean",
                Sqlite => "integer",
                SqlServer => "bit",
            }
            .into(),
            T::Entero16 => if d == Sqlite { "integer" } else { "smallint" }.into(),
            T::Entero32 => match d {
                MySql | MariaDb | SqlServer => "int",
                Postgres | Sqlite => "integer",
            }
            .into(),
            T::Entero64 => if d == Sqlite { "integer" } else { "bigint" }.into(),
            T::Decimal { precision, escala } => match d {
                Postgres => format!("numeric({precision},{escala})"),
                Sqlite => "numeric".into(),
                _ => format!("decimal({precision},{escala})"),
            },
            T::Real32 => match d {
                MySql | MariaDb => "float",
                Sqlite => "real",
                _ => "real",
            }
            .into(),
            T::Real64 => match d {
                MySql | MariaDb => "double",
                Postgres => "double precision",
                Sqlite => "real",
                SqlServer => "float",
            }
            .into(),
            T::Texto { longitud } => match (d, longitud) {
                (Sqlite, _) => "text".into(),
                (SqlServer, Some(n)) if *n <= 4000 => format!("nvarchar({n})"),
                (SqlServer, _) => "nvarchar(max)".into(),
                (Postgres, None) => "varchar".into(),
                (MySql | MariaDb, None) => "varchar(255)".into(),
                (_, Some(n)) => format!("varchar({n})"),
            },
            T::TextoFijo { longitud } => match d {
                Sqlite => "text".into(),
                SqlServer => format!("nchar({longitud})"),
                _ => format!("char({longitud})"),
            },
            T::TextoLargo => match d {
                MySql | MariaDb => "longtext",
                SqlServer => "nvarchar(max)",
                _ => "text",
            }
            .into(),
            T::Binario { longitud } => match (d, longitud) {
                (Postgres, _) => "bytea".into(),
                (Sqlite, _) => "blob".into(),
                (MySql | MariaDb, Some(n)) => format!("varbinary({n})"),
                (MySql | MariaDb, None) => "longblob".into(),
                (SqlServer, Some(n)) if *n <= 8000 => format!("varbinary({n})"),
                (SqlServer, _) => "varbinary(max)".into(),
            },
            T::Fecha => if d == Sqlite { "text" } else { "date" }.into(),
            T::Hora => if d == Sqlite { "text" } else { "time" }.into(),
            T::FechaHora => match d {
                MySql | MariaDb => "datetime(6)",
                Postgres => "timestamp",
                Sqlite => "text",
                SqlServer => "datetime2",
            }
            .into(),
            T::FechaHoraZona => match d {
                MySql | MariaDb => "timestamp",
                Postgres => "timestamptz",
                Sqlite => "text",
                SqlServer => "datetimeoffset",
            }
            .into(),
            T::Uuid => match d {
                MySql => "char(36)",
                MariaDb => "uuid",
                Postgres => "uuid",
                Sqlite => "text",
                SqlServer => "uniqueidentifier",
            }
            .into(),
            T::Json => match d {
                MySql | MariaDb => "json",
                Postgres => "jsonb",
                Sqlite => "text",
                SqlServer => "nvarchar(max)",
            }
            .into(),
            T::Nativo(s) => s.clone(),
        }
    }

    /// Tipo genérico a partir del tipo que da el servidor (lo contrario de
    /// [`TipoColumna::sql`]); lo desconocido es `Nativo`.
    pub fn desde_servidor(dialecto: Dialecto, tipo: &str) -> TipoColumna {
        use TipoColumna as T;
        let original = tipo.trim();
        let t = original.to_lowercase();
        let (base, args) = match t.find('(') {
            Some(i) => (t[..i].trim().to_string(), t[i + 1..t.rfind(')').unwrap_or(t.len())].trim().to_string()),
            None => (t.clone(), String::new()),
        };
        // Lo que va detrás del paréntesis (unsigned, with time zone…).
        let resto = t.rfind(')').map(|i| t[i + 1..].trim().to_string()).unwrap_or_default();
        let base = base.trim_end_matches(" unsigned").trim().to_string();
        let numeros: Vec<u32> = args.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        let n = numeros.first().copied();
        let max = args.trim() == "max";
        let mysql = matches!(dialecto, Dialecto::MySql | Dialecto::MariaDb);
        match base.as_str() {
            "bool" | "boolean" => T::Booleano,
            "bit" if dialecto == Dialecto::SqlServer || n.is_none_or(|x| x == 1) => T::Booleano,
            "tinyint" if mysql && n == Some(1) => T::Booleano,
            "smallint" | "int2" | "smallserial" => T::Entero16,
            "tinyint" => T::Entero16,
            "int" | "integer" | "int4" | "mediumint" | "serial" if !(dialecto == Dialecto::Sqlite && base == "integer") => T::Entero32,
            "integer" => T::Entero64,
            "bigint" | "int8" | "bigserial" => T::Entero64,
            "decimal" | "numeric" | "number" if numeros.len() == 2 => {
                T::Decimal { precision: numeros[0].min(255) as u8, escala: numeros[1].min(255) as u8 }
            }
            "decimal" | "numeric" if n.is_some() => T::Decimal { precision: n.unwrap_or(18).min(255) as u8, escala: 0 },
            "real" if matches!(dialecto, Dialecto::Sqlite) => T::Real64,
            "real" | "float4" => T::Real32,
            "float" if mysql && n.is_none_or(|x| x <= 24) => T::Real32,
            "float" if dialecto == Dialecto::SqlServer && n.is_some_and(|x| x <= 24) => T::Real32,
            "double" | "double precision" | "float8" | "float" => T::Real64,
            "varchar" | "character varying" | "nvarchar" | "varchar2" | "nvarchar2" if max => T::TextoLargo,
            "varchar" | "character varying" | "nvarchar" | "varchar2" | "nvarchar2" => T::Texto { longitud: n },
            "char" | "character" | "nchar" | "bpchar" if n.is_some() => T::TextoFijo { longitud: n.unwrap_or(1) },
            "text" | "longtext" | "mediumtext" | "tinytext" | "clob" | "ntext" | "citext" => T::TextoLargo,
            "bytea" | "blob" | "longblob" | "mediumblob" | "tinyblob" | "image" => T::Binario { longitud: None },
            "varbinary" | "binary" if max => T::Binario { longitud: None },
            "varbinary" | "binary" => T::Binario { longitud: n },
            "date" => T::Fecha,
            "time" | "time without time zone" => T::Hora,
            "datetime" | "datetime2" | "smalldatetime" | "timestamp without time zone" => T::FechaHora,
            "timestamp" if mysql => T::FechaHoraZona,
            "timestamp" if resto.contains("with time zone") && !resto.contains("without") => T::FechaHoraZona,
            "timestamp" => T::FechaHora,
            "timestamptz" | "timestamp with time zone" | "datetimeoffset" => T::FechaHoraZona,
            "uuid" | "uniqueidentifier" => T::Uuid,
            "json" | "jsonb" => T::Json,
            _ => T::Nativo(original.to_string()),
        }
    }

    fn es_entero(&self) -> bool {
        matches!(self, TipoColumna::Entero16 | TipoColumna::Entero32 | TipoColumna::Entero64)
    }
}

/// Columna en el diseñador.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefColumna {
    pub nombre: String,
    pub tipo: TipoColumna,
    pub nulable: bool,
    /// Expresión SQL del valor por defecto (tal cual).
    pub defecto: Option<String>,
    /// AUTO_INCREMENT, SERIAL/IDENTITY, IDENTITY(1,1) o INTEGER PRIMARY
    /// KEY de SQLite.
    pub autoincremento: bool,
    pub comentario: Option<String>,
    /// Columna generada (`GENERATED ALWAYS AS (…)`), si lo es.
    pub generada: Option<String>,
    /// Intercalación (collation).
    pub intercalacion: Option<String>,
    /// Nombre que tenía al cargar la definición (para detectar
    /// renombrados en [`alterar_tabla`]); `None` en columnas nuevas.
    pub nombre_original: Option<String>,
}

/// Acción referencial de una clave foránea.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AccionReferencial {
    #[default]
    SinAccion,
    Restringir,
    Cascada,
    PonerNulo,
    PonerDefecto,
}

/// Clave foránea en el diseñador.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefForanea {
    pub nombre: Option<String>,
    pub columnas: Vec<String>,
    pub destino: RefTabla,
    pub columnas_destino: Vec<String>,
    pub al_borrar: AccionReferencial,
    pub al_actualizar: AccionReferencial,
}

/// Índice en el diseñador.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefIndice {
    pub nombre: String,
    pub columnas: Vec<(String, bool)>,
    pub unico: bool,
    /// Método (`btree`, `gin`, `hash`…), donde exista.
    pub metodo: Option<String>,
    /// Índice parcial (`WHERE …`), donde exista.
    pub condicion: Option<String>,
}

/// Definición completa de una tabla.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinicionTabla {
    pub tabla: RefTabla,
    pub columnas: Vec<DefColumna>,
    pub clave_primaria: Vec<String>,
    pub nombre_clave_primaria: Option<String>,
    /// Restricciones UNIQUE (nombre, columnas).
    pub unicas: Vec<(Option<String>, Vec<String>)>,
    /// Restricciones CHECK (nombre, expresión).
    pub comprobaciones: Vec<(Option<String>, String)>,
    pub foraneas: Vec<DefForanea>,
    pub indices: Vec<DefIndice>,
    pub comentario: Option<String>,
    /// Opciones propias del motor (`ENGINE`, `CHARSET`, `WITHOUT ROWID`,
    /// `TABLESPACE`…), como pares clave/valor.
    pub opciones: Vec<(String, String)>,
}

/// Script generado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptDdl {
    pub sentencias: Vec<String>,
    /// Avisos en español: «SQLite no permite cambiar el tipo: se
    /// reconstruirá la tabla copiando los datos», «se perderán datos al
    /// acortar la columna»…
    pub avisos: Vec<String>,
    /// El script destruye datos (borra columnas o tablas, acorta tipos).
    pub destructivo: bool,
}

impl ScriptDdl {
    /// Las sentencias unidas en un script (con `GO` entre lotes en SQL
    /// Server cuando hace falta).
    pub fn texto(&self) -> String {
        let mut s = String::new();
        for x in &self.sentencias {
            s.push_str(x);
            if !x.trim_end().ends_with(';') {
                s.push(';');
            }
            s.push('\n');
        }
        s
    }
}

/// Generador de DDL.
struct Ddl {
    d: Dialecto,
}

impl Ddl {
    fn id(&self, n: &str) -> String {
        self.d.citar_si_hace_falta(n)
    }

    fn tabla(&self, t: &RefTabla) -> String {
        t.sql(self.d)
    }

    /// Procedimiento del sistema de SQL Server que actúa en la base de la
    /// tabla: `CONTABILIDAD.sys.sp_rename` se ejecuta en el contexto de
    /// CONTABILIDAD aunque la sesión esté en otra base (`sp_rename` y las
    /// propiedades extendidas resuelven los nombres en la base actual).
    fn proc_sqlserver(&self, t: &RefTabla, proc: &str) -> String {
        match t.base.as_deref().filter(|b| !b.is_empty()) {
            Some(b) => format!("{}.sys.{proc}", self.id(b)),
            None => proc.to_string(),
        }
    }

    /// Vista de catálogo de SQL Server en la base de la tabla
    /// (`CONTABILIDAD.sys.columns`).
    fn sys_sqlserver(&self, t: &RefTabla, vista: &str) -> String {
        match t.base.as_deref().filter(|b| !b.is_empty()) {
            Some(b) => format!("{}.sys.{vista}", self.id(b)),
            None => format!("sys.{vista}"),
        }
    }

    fn lista(&self, cols: &[String]) -> String {
        cols.iter().map(|c| self.id(c)).collect::<Vec<_>>().join(", ")
    }

    fn accion(&self, a: AccionReferencial) -> Result<Option<&'static str>> {
        Ok(match a {
            AccionReferencial::SinAccion => None,
            AccionReferencial::Restringir if self.d == Dialecto::SqlServer => Some("NO ACTION"),
            AccionReferencial::Restringir => Some("RESTRICT"),
            AccionReferencial::Cascada => Some("CASCADE"),
            AccionReferencial::PonerNulo => Some("SET NULL"),
            AccionReferencial::PonerDefecto if matches!(self.d, Dialecto::MySql | Dialecto::MariaDb) => {
                return Err(Error::NoSoportado { operacion: "ON DELETE/UPDATE SET DEFAULT".into(), dialecto: self.d });
            }
            AccionReferencial::PonerDefecto => Some("SET DEFAULT"),
        })
    }

    /// Definición de una columna. `pk_en_linea`: SQLite con
    /// `INTEGER PRIMARY KEY` (autoincremento).
    fn columna(&self, c: &DefColumna, pk_en_linea: bool, avisos: &mut Vec<String>) -> Result<String> {
        use Dialecto::*;
        let d = self.d;
        let mut s = self.id(&c.nombre);
        // Columna calculada de SQL Server: sin tipo.
        if let (Some(g), SqlServer) = (&c.generada, d) {
            s.push_str(&format!(" AS ({g}) PERSISTED"));
            return Ok(s);
        }
        if c.autoincremento && !c.tipo.es_entero() {
            return Err(Error::Invalido(format!("La columna «{}» es autoincremental pero no es de tipo entero", c.nombre)));
        }
        if pk_en_linea {
            s.push_str(" INTEGER PRIMARY KEY");
            if !c.nulable {
                s.push_str(" NOT NULL");
            }
            return Ok(s);
        }
        s.push(' ');
        s.push_str(&c.tipo.sql(d));
        if let Some(col) = &c.intercalacion {
            match d {
                Postgres => s.push_str(&format!(" COLLATE {}", d.citar(col))),
                _ => s.push_str(&format!(" COLLATE {col}")),
            }
        }
        if let Some(g) = &c.generada {
            match d {
                MySql | MariaDb | Postgres => s.push_str(&format!(" GENERATED ALWAYS AS ({g}) STORED")),
                _ => s.push_str(&format!(" GENERATED ALWAYS AS ({g})")),
            }
        }
        if c.autoincremento {
            match d {
                MySql | MariaDb => s.push_str(" AUTO_INCREMENT"),
                Postgres => s.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
                SqlServer => s.push_str(" IDENTITY(1,1)"),
                Sqlite => {
                    return Err(Error::Invalido(format!(
                        "En SQLite solo la clave primaria de una sola columna entera puede ser autoincremental («{}»)",
                        c.nombre
                    )));
                }
            }
        }
        if !c.nulable {
            s.push_str(" NOT NULL");
        } else if d == SqlServer && c.generada.is_none() {
            s.push_str(" NULL");
        }
        if let Some(def) = &c.defecto
            && c.generada.is_none()
        {
            s.push_str(&format!(" DEFAULT {def}"));
        }
        if let Some(com) = &c.comentario
            && matches!(d, MySql | MariaDb)
        {
            s.push_str(&format!(" COMMENT {}", d.literal_texto(com)));
        }
        let _ = avisos;
        Ok(s)
    }

    fn foranea(&self, f: &DefForanea) -> Result<String> {
        if f.columnas.is_empty() || f.columnas.len() != f.columnas_destino.len() {
            return Err(Error::Invalido("Una clave foránea necesita las mismas columnas en las dos tablas".into()));
        }
        let mut s = String::new();
        if let Some(n) = &f.nombre {
            s.push_str(&format!("CONSTRAINT {} ", self.id(n)));
        }
        // En SQLite la tabla destino va sin esquema. Sin base en ningún
        // motor: una clave foránea solo puede apuntar a su misma base.
        let destino = if self.d == Dialecto::Sqlite { self.id(&f.destino.nombre) } else { self.tabla(&f.destino.sin_base()) };
        s.push_str(&format!(
            "FOREIGN KEY ({}) REFERENCES {destino} ({})",
            self.lista(&f.columnas),
            self.lista(&f.columnas_destino)
        ));
        if let Some(a) = self.accion(f.al_borrar)? {
            s.push_str(&format!(" ON DELETE {a}"));
        }
        if let Some(a) = self.accion(f.al_actualizar)? {
            s.push_str(&format!(" ON UPDATE {a}"));
        }
        Ok(s)
    }

    fn unica(&self, nombre: &Option<String>, cols: &[String]) -> String {
        match nombre {
            Some(n) => format!("CONSTRAINT {} UNIQUE ({})", self.id(n), self.lista(cols)),
            None => format!("UNIQUE ({})", self.lista(cols)),
        }
    }

    fn comprobacion(&self, nombre: &Option<String>, e: &str) -> String {
        match nombre {
            Some(n) => format!("CONSTRAINT {} CHECK ({e})", self.id(n)),
            None => format!("CHECK ({e})"),
        }
    }

    fn indice(&self, t: &RefTabla, i: &DefIndice, avisos: &mut Vec<String>) -> Result<String> {
        use Dialecto::*;
        if i.columnas.is_empty() {
            return Err(Error::Invalido(format!("El índice «{}» no tiene columnas", i.nombre)));
        }
        let cols = i
            .columnas
            .iter()
            .map(|(c, desc)| format!("{}{}", self.id(c), if *desc { " DESC" } else { "" }))
            .collect::<Vec<_>>()
            .join(", ");
        let unico = if i.unico { "UNIQUE " } else { "" };
        let mut s = match self.d {
            Sqlite => {
                // En SQLite el esquema va en el nombre del índice.
                let nombre = match &t.esquema {
                    Some(e) => format!("{}.{}", self.id(e), self.id(&i.nombre)),
                    None => self.id(&i.nombre),
                };
                format!("CREATE {unico}INDEX {nombre} ON {} ({cols})", self.id(&t.nombre))
            }
            SqlServer => {
                let tipo = match i.metodo.as_deref().map(str::to_uppercase).as_deref() {
                    Some("CLUSTERED") => "CLUSTERED ",
                    Some("NONCLUSTERED") => "NONCLUSTERED ",
                    Some(otro) => {
                        avisos.push(format!("SQL Server no tiene el método de índice «{otro}»; se usa el normal"));
                        ""
                    }
                    None => "",
                };
                format!("CREATE {unico}{tipo}INDEX {} ON {} ({cols})", self.id(&i.nombre), self.tabla(t))
            }
            Postgres => {
                let metodo = i.metodo.as_ref().map(|m| format!(" USING {m}")).unwrap_or_default();
                format!("CREATE {unico}INDEX {} ON {}{metodo} ({cols})", self.id(&i.nombre), self.tabla(t))
            }
            MySql | MariaDb => {
                let metodo = i.metodo.as_ref().map(|m| format!(" USING {}", m.to_uppercase())).unwrap_or_default();
                format!("CREATE {unico}INDEX {} ON {} ({cols}){metodo}", self.id(&i.nombre), self.tabla(t))
            }
        };
        if let Some(c) = &i.condicion {
            if matches!(self.d, MySql | MariaDb) {
                return Err(Error::NoSoportado { operacion: format!("el índice parcial «{}» (WHERE)", i.nombre), dialecto: self.d });
            }
            s.push_str(&format!(" WHERE {c}"));
        }
        if self.d == Sqlite && i.metodo.is_some() {
            avisos.push(format!("SQLite no tiene métodos de índice: se ignora el de «{}»", i.nombre));
        }
        Ok(s)
    }

    /// Comentarios de tabla y columnas en sentencias aparte (PostgreSQL y
    /// SQL Server).
    fn comentarios(&self, def: &DefinicionTabla, avisos: &mut Vec<String>) -> Vec<String> {
        let mut v = Vec::new();
        match self.d {
            Dialecto::Postgres => {
                if let Some(c) = &def.comentario {
                    v.push(format!("COMMENT ON TABLE {} IS {}", self.tabla(&def.tabla), self.d.literal_texto(c)));
                }
                for col in &def.columnas {
                    if let Some(c) = &col.comentario {
                        v.push(format!(
                            "COMMENT ON COLUMN {}.{} IS {}",
                            self.tabla(&def.tabla),
                            self.id(&col.nombre),
                            self.d.literal_texto(c)
                        ));
                    }
                }
            }
            Dialecto::SqlServer => {
                if let Some(c) = &def.comentario {
                    v.push(self.propiedad_sqlserver(&def.tabla, None, c, false));
                }
                for col in &def.columnas {
                    if let Some(c) = &col.comentario {
                        v.push(self.propiedad_sqlserver(&def.tabla, Some(&col.nombre), c, false));
                    }
                }
            }
            Dialecto::Sqlite => {
                if def.comentario.is_some() || def.columnas.iter().any(|c| c.comentario.is_some()) {
                    avisos.push("SQLite no guarda comentarios de tablas ni de columnas: se omiten".into());
                }
            }
            _ => {}
        }
        v
    }

    fn propiedad_sqlserver(&self, t: &RefTabla, columna: Option<&str>, texto: &str, actualizar: bool) -> String {
        let lit = |s: &str| self.d.literal_texto(s);
        let proc = self.proc_sqlserver(t, if actualizar { "sp_updateextendedproperty" } else { "sp_addextendedproperty" });
        let esquema = t.esquema.as_deref().unwrap_or("dbo");
        let mut s = format!(
            "EXEC {proc} @name = N'MS_Description', @value = {}, @level0type = N'SCHEMA', @level0name = {}, \
             @level1type = N'TABLE', @level1name = {}",
            lit(texto),
            lit(esquema),
            lit(&t.nombre)
        );
        if let Some(c) = columna {
            s.push_str(&format!(", @level2type = N'COLUMN', @level2name = {}", lit(c)));
        }
        s
    }

    fn crear(&self, def: &DefinicionTabla, nombre: Option<&RefTabla>) -> Result<ScriptDdl> {
        use Dialecto::*;
        let d = self.d;
        validar_definicion(d, def)?;
        let mut avisos = Vec::new();
        let tabla = nombre.unwrap_or(&def.tabla);
        // SQLite: INTEGER PRIMARY KEY en la columna.
        let pk_en_linea = d == Sqlite
            && def.clave_primaria.len() == 1
            && def.columnas.iter().any(|c| c.nombre == def.clave_primaria[0] && c.autoincremento);
        let mut partes = Vec::new();
        for c in &def.columnas {
            let en_linea = pk_en_linea && c.nombre == def.clave_primaria[0];
            partes.push(self.columna(c, en_linea, &mut avisos)?);
        }
        if !def.clave_primaria.is_empty() && !pk_en_linea {
            let pk = format!("PRIMARY KEY ({})", self.lista(&def.clave_primaria));
            partes.push(match &def.nombre_clave_primaria {
                Some(n) => format!("CONSTRAINT {} {pk}", self.id(n)),
                None => pk,
            });
        }
        for (n, cols) in &def.unicas {
            partes.push(self.unica(n, cols));
        }
        for (n, e) in &def.comprobaciones {
            partes.push(self.comprobacion(n, e));
        }
        for f in &def.foraneas {
            partes.push(self.foranea(f)?);
        }
        let mut s = format!("CREATE TABLE {} (\n  {}\n)", self.tabla(tabla), partes.join(",\n  "));
        // Opciones del motor.
        let mut opciones = Vec::new();
        for (k, v) in &def.opciones {
            match d {
                MySql | MariaDb => opciones.push(if v.is_empty() { k.clone() } else { format!("{k}={v}") }),
                Sqlite => {
                    let k2 = k.to_uppercase();
                    if k2 == "WITHOUT ROWID" || k2 == "STRICT" {
                        if v.is_empty() || v.eq_ignore_ascii_case("true") || v == "1" {
                            opciones.push(k2);
                        }
                    } else {
                        avisos.push(format!("SQLite no tiene la opción de tabla «{k}»: se omite"));
                    }
                }
                Postgres => {
                    if k.eq_ignore_ascii_case("TABLESPACE") {
                        opciones.push(format!("TABLESPACE {}", self.id(v)));
                    } else {
                        opciones.push(format!("WITH ({k} = {v})"));
                    }
                }
                SqlServer => {
                    if k.eq_ignore_ascii_case("ON") {
                        opciones.push(format!("ON {}", self.d.citar(v)));
                    } else {
                        avisos.push(format!("La opción «{k}» no se aplica en SQL Server"));
                    }
                }
            }
        }
        if let (Some(c), MySql | MariaDb) = (&def.comentario, d) {
            opciones.push(format!("COMMENT={}", d.literal_texto(c)));
        }
        if !opciones.is_empty() {
            let sep = if d == Sqlite { ", " } else { " " };
            s.push(' ');
            s.push_str(&opciones.join(sep));
        }
        let mut sentencias = vec![s];
        for i in &def.indices {
            sentencias.push(self.indice(tabla, i, &mut avisos)?);
        }
        let mut def2 = def.clone();
        def2.tabla = tabla.clone();
        sentencias.extend(self.comentarios(&def2, &mut avisos));
        Ok(ScriptDdl { sentencias, avisos, destructivo: false })
    }
}

fn validar_definicion(d: Dialecto, def: &DefinicionTabla) -> Result<()> {
    if def.tabla.nombre.trim().is_empty() {
        return Err(Error::Invalido("La tabla no tiene nombre".into()));
    }
    if def.columnas.is_empty() {
        return Err(Error::Invalido(format!("La tabla «{}» no tiene columnas", def.tabla.nombre)));
    }
    let mut vistos: Vec<String> = Vec::new();
    for c in &def.columnas {
        if c.nombre.trim().is_empty() {
            return Err(Error::Invalido("Hay una columna sin nombre".into()));
        }
        let l = c.nombre.to_lowercase();
        if vistos.contains(&l) {
            return Err(Error::Invalido(format!("La columna «{}» está repetida", c.nombre)));
        }
        vistos.push(l);
    }
    let existe = |n: &String| def.columnas.iter().any(|c| &c.nombre == n);
    for n in def.clave_primaria.iter().chain(def.unicas.iter().flat_map(|(_, v)| v)).chain(def.foraneas.iter().flat_map(|f| &f.columnas)) {
        if !existe(n) {
            return Err(Error::Invalido(format!("La restricción usa la columna «{n}», que no existe")));
        }
    }
    for i in &def.indices {
        for (c, _) in &i.columnas {
            if !existe(c) {
                return Err(Error::Invalido(format!("El índice «{}» usa la columna «{c}», que no existe", i.nombre)));
            }
        }
    }
    let autos: Vec<&DefColumna> = def.columnas.iter().filter(|c| c.autoincremento).collect();
    if autos.len() > 1 && d != Dialecto::Postgres {
        return Err(Error::Invalido(format!("{d} solo admite una columna autoincremental por tabla")));
    }
    for a in &autos {
        let en_pk = def.clave_primaria.contains(&a.nombre);
        match d {
            Dialecto::Sqlite if !(en_pk && def.clave_primaria.len() == 1) => {
                return Err(Error::Invalido(format!(
                    "En SQLite solo la clave primaria de una sola columna entera puede ser autoincremental («{}»)",
                    a.nombre
                )));
            }
            Dialecto::MySql | Dialecto::MariaDb
                if !en_pk
                    && !def.unicas.iter().any(|(_, v)| v.first() == Some(&a.nombre))
                    && !def.indices.iter().any(|i| i.columnas.first().is_some_and(|(c, _)| c == &a.nombre)) =>
            {
                return Err(Error::Invalido(format!(
                    "En {d} la columna autoincremental «{}» tiene que formar parte de una clave",
                    a.nombre
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

/// CREATE TABLE (más índices y comentarios en sentencias aparte).
pub fn crear_tabla(dialecto: Dialecto, def: &DefinicionTabla) -> Result<ScriptDdl> {
    Ddl { d: dialecto }.crear(def, None)
}

/// Pareja de columnas antes/después en un cambio.
struct ParCol<'a> {
    antes: &'a DefColumna,
    despues: &'a DefColumna,
}

/// ¿El cambio de tipo puede perder datos?
fn estrecha(a: &TipoColumna, b: &TipoColumna) -> bool {
    use TipoColumna as T;
    let rango_entero = |t: &T| match t {
        T::Booleano => Some(1),
        T::Entero16 => Some(16),
        T::Entero32 => Some(32),
        T::Entero64 => Some(64),
        _ => None,
    };
    if a == b {
        return false;
    }
    if let (Some(x), Some(y)) = (rango_entero(a), rango_entero(b)) {
        return y < x;
    }
    match (a, b) {
        (T::Texto { longitud: x }, T::Texto { longitud: y }) => match (x, y) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(x), Some(y)) => y < x,
        },
        (T::Texto { .. } | T::TextoFijo { .. }, T::TextoLargo) => false,
        (T::TextoFijo { longitud: x }, T::Texto { longitud: y }) => y.is_some_and(|y| y < *x),
        (T::Decimal { precision: p1, escala: e1 }, T::Decimal { precision: p2, escala: e2 }) => {
            p2 < p1 || e2 < e1 || (p2 - e2) < (p1 - e1)
        }
        (T::Entero16 | T::Entero32, T::Entero64 | T::Decimal { .. } | T::Real64) => false,
        (T::Real32, T::Real64) => false,
        (T::Fecha, T::FechaHora | T::FechaHoraZona) => false,
        (T::FechaHora, T::FechaHoraZona) => false,
        (_, T::TextoLargo) => false,
        _ => true,
    }
}

/// ALTER TABLE para pasar de `antes` a `despues`. En SQLite, los cambios
/// que ALTER no admite se hacen reconstruyendo la tabla (crear nueva,
/// copiar, borrar, renombrar) dentro de una transacción.
///
/// Las columnas de `despues` se emparejan con las de `antes` por
/// `nombre_original` (las que no lo tienen son nuevas); las de `antes`
/// sin pareja se borran. Para borrar restricciones hace falta su nombre
/// (el que da la introspección).
///
/// En SQLite la reconstrucción lleva su propia transacción (`PRAGMA
/// foreign_keys = OFF`, `BEGIN` … `COMMIT`, `PRAGMA foreign_keys = ON`):
/// hay que ejecutar el script tal cual, sin envolverlo en otra.
pub fn alterar_tabla(dialecto: Dialecto, antes: &DefinicionTabla, despues: &DefinicionTabla) -> Result<ScriptDdl> {
    use Dialecto::*;
    let d = dialecto;
    let g = Ddl { d };
    validar_definicion(d, despues)?;
    if antes.tabla.esquema != despues.tabla.esquema {
        return Err(Error::Invalido("Cambiar la tabla de esquema no está disponible en el diseñador".into()));
    }
    let mut avisos = Vec::new();
    let mut destructivo = false;
    // Emparejar columnas.
    let mut pares: Vec<ParCol> = Vec::new();
    let mut nuevas: Vec<&DefColumna> = Vec::new();
    for c in &despues.columnas {
        match c.nombre_original.as_ref().and_then(|o| antes.columnas.iter().find(|a| &a.nombre == o)) {
            Some(a) => pares.push(ParCol { antes: a, despues: c }),
            None => nuevas.push(c),
        }
    }
    let borradas: Vec<&DefColumna> =
        antes.columnas.iter().filter(|a| !pares.iter().any(|p| std::ptr::eq(p.antes, *a))).collect();
    let renombradas: Vec<&ParCol> = pares.iter().filter(|p| p.antes.nombre != p.despues.nombre).collect();
    let cambia_def = |p: &ParCol| {
        let (a, b) = (p.antes, p.despues);
        a.tipo != b.tipo
            || a.nulable != b.nulable
            || a.defecto != b.defecto
            || a.autoincremento != b.autoincremento
            || a.generada != b.generada
            || a.intercalacion != b.intercalacion
    };
    let modificadas: Vec<&ParCol> = pares.iter().filter(|p| cambia_def(p)).collect();
    for p in &modificadas {
        if estrecha(&p.antes.tipo, &p.despues.tipo) {
            destructivo = true;
            avisos.push(format!(
                "La columna «{}» pasa de {} a {}: los valores que no quepan se perderán o darán error",
                p.despues.nombre,
                p.antes.tipo.sql(d),
                p.despues.tipo.sql(d)
            ));
        }
        if p.antes.nulable && !p.despues.nulable && p.despues.defecto.is_none() {
            avisos.push(format!("Si «{}» tiene valores NULL, ponerla NOT NULL fallará", p.despues.nombre));
        }
    }
    for b in &borradas {
        destructivo = true;
        avisos.push(format!("Se borrará la columna «{}» con todos sus datos", b.nombre));
    }
    for n in &nuevas {
        if !n.nulable && n.defecto.is_none() && n.generada.is_none() && !n.autoincremento {
            avisos.push(format!("Si la tabla tiene filas, añadir «{}» NOT NULL sin valor por defecto fallará", n.nombre));
        }
    }
    let cambia_pk = mapear(&antes.clave_primaria, &pares) != despues.clave_primaria;
    let unicas_antes: Vec<(Option<String>, Vec<String>)> = antes.unicas.iter().map(|(n, v)| (n.clone(), mapear(v, &pares))).collect();
    let fks_antes: Vec<DefForanea> = antes.foraneas.iter().map(|f| DefForanea { columnas: mapear(&f.columnas, &pares), ..f.clone() }).collect();
    let unicas_quitadas: Vec<&(Option<String>, Vec<String>)> =
        antes.unicas.iter().zip(&unicas_antes).filter(|(_, m)| !despues.unicas.contains(m)).map(|(o, _)| o).collect();
    let unicas_nuevas: Vec<&(Option<String>, Vec<String>)> = despues.unicas.iter().filter(|u| !unicas_antes.contains(u)).collect();
    let fks_quitadas: Vec<&DefForanea> =
        antes.foraneas.iter().zip(&fks_antes).filter(|(_, m)| !despues.foraneas.contains(m)).map(|(o, _)| o).collect();
    let fks_nuevas: Vec<&DefForanea> = despues.foraneas.iter().filter(|f| !fks_antes.contains(f)).collect();
    let checks_quitados: Vec<&(Option<String>, String)> =
        antes.comprobaciones.iter().filter(|c| !despues.comprobaciones.contains(c)).collect();
    let checks_nuevos: Vec<&(Option<String>, String)> =
        despues.comprobaciones.iter().filter(|c| !antes.comprobaciones.contains(c)).collect();
    let renombra_tabla = antes.tabla.nombre != despues.tabla.nombre;

    // SQLite: ¿hace falta reconstruir?
    if d == Sqlite {
        let borra_complicada = borradas.iter().any(|b| {
            antes.clave_primaria.contains(&b.nombre)
                || antes.unicas.iter().any(|(_, v)| v.contains(&b.nombre))
                || antes.foraneas.iter().any(|f| f.columnas.contains(&b.nombre))
                || antes.indices.iter().any(|i| i.columnas.iter().any(|(c, _)| c == &b.nombre))
        });
        let nueva_complicada = nuevas.iter().any(|n| {
            despues.clave_primaria.contains(&n.nombre)
                || despues.unicas.iter().any(|(_, v)| v.contains(&n.nombre))
                || n.autoincremento
                || (!n.nulable && n.defecto.is_none())
                || n.defecto.as_deref().is_some_and(|x| x.contains('(') || x.to_uppercase().starts_with("CURRENT_"))
                || n.generada.is_some()
        });
        let reconstruir = !modificadas.is_empty()
            || cambia_pk
            || !unicas_quitadas.is_empty()
            || !unicas_nuevas.is_empty()
            || !fks_quitadas.is_empty()
            || !fks_nuevas.is_empty()
            || !checks_quitados.is_empty()
            || !checks_nuevos.is_empty()
            || borra_complicada
            || nueva_complicada;
        if reconstruir {
            return reconstruir_sqlite(&g, antes, despues, &pares, avisos, destructivo);
        }
    }

    let t_antes = g.tabla(&antes.tabla);
    let t = t_antes.clone();
    let mut v: Vec<String> = Vec::new();
    // 1. Quitar índices que cambian o desaparecen.
    let indices_quitados: Vec<&DefIndice> = antes
        .indices
        .iter()
        .filter(|i| !despues.indices.iter().any(|j| j.nombre == i.nombre && j.unico == i.unico && j.metodo == i.metodo && j.condicion == i.condicion && j.columnas == mapear_pares(&i.columnas, &pares)))
        .collect();
    for i in &indices_quitados {
        v.push(match d {
            MySql | MariaDb | SqlServer => format!("DROP INDEX {} ON {t}", g.id(&i.nombre)),
            Postgres => match &antes.tabla.esquema {
                Some(e) => format!("DROP INDEX {}.{}", g.id(e), g.id(&i.nombre)),
                None => format!("DROP INDEX {}", g.id(&i.nombre)),
            },
            Sqlite => format!("DROP INDEX {}", g.id(&i.nombre)),
        });
    }
    // 2. Quitar restricciones.
    let nombre_obligatorio = |n: &Option<String>, que: &str| {
        n.clone().ok_or_else(|| Error::Invalido(format!("Para quitar {que} hace falta su nombre; refresque la definición de la tabla")))
    };
    for f in &fks_quitadas {
        let n = nombre_obligatorio(&f.nombre, "una clave foránea")?;
        v.push(match d {
            MySql | MariaDb => format!("ALTER TABLE {t} DROP FOREIGN KEY {}", g.id(&n)),
            _ => format!("ALTER TABLE {t} DROP CONSTRAINT {}", g.id(&n)),
        });
    }
    for (n, _) in &unicas_quitadas {
        let n = nombre_obligatorio(n, "una restricción UNIQUE")?;
        v.push(match d {
            MySql | MariaDb => format!("ALTER TABLE {t} DROP INDEX {}", g.id(&n)),
            _ => format!("ALTER TABLE {t} DROP CONSTRAINT {}", g.id(&n)),
        });
    }
    for (n, _) in &checks_quitados {
        let n = nombre_obligatorio(n, "una comprobación CHECK")?;
        v.push(match d {
            MySql => format!("ALTER TABLE {t} DROP CHECK {}", g.id(&n)),
            _ => format!("ALTER TABLE {t} DROP CONSTRAINT {}", g.id(&n)),
        });
    }
    if cambia_pk && !antes.clave_primaria.is_empty() {
        v.push(match d {
            MySql | MariaDb => format!("ALTER TABLE {t} DROP PRIMARY KEY"),
            Postgres => {
                let n = antes.nombre_clave_primaria.clone().unwrap_or_else(|| format!("{}_pkey", antes.tabla.nombre));
                format!("ALTER TABLE {t} DROP CONSTRAINT {}", g.id(&n))
            }
            _ => format!("ALTER TABLE {t} DROP CONSTRAINT {}", g.id(&nombre_obligatorio(&antes.nombre_clave_primaria, "la clave primaria")?)),
        });
    }
    // 3. Renombrar columnas (MySQL: con CHANGE si además cambia la definición).
    for p in &renombradas {
        let cambia = cambia_def(p) || p.antes.comentario != p.despues.comentario;
        match d {
            MySql | MariaDb if cambia => {
                v.push(format!("ALTER TABLE {t} CHANGE COLUMN {} {}", g.id(&p.antes.nombre), g.columna(p.despues, false, &mut avisos)?));
            }
            SqlServer => v.push(format!(
                "EXEC {} {}, {}, 'COLUMN'",
                g.proc_sqlserver(&antes.tabla, "sp_rename"),
                d.literal_texto(&format!("{}.{}", antes.tabla.sin_base().sql(d), g.id(&p.antes.nombre))),
                d.literal_texto(&p.despues.nombre)
            )),
            _ => v.push(format!("ALTER TABLE {t} RENAME COLUMN {} TO {}", g.id(&p.antes.nombre), g.id(&p.despues.nombre))),
        }
    }
    // 4. Borrar columnas.
    for b in &borradas {
        v.push(format!("ALTER TABLE {t} DROP COLUMN {}", g.id(&b.nombre)));
    }
    // 5. Añadir columnas.
    for n in &nuevas {
        let def = g.columna(n, false, &mut avisos)?;
        v.push(match d {
            SqlServer => format!("ALTER TABLE {t} ADD {def}"),
            _ => format!("ALTER TABLE {t} ADD COLUMN {def}"),
        });
    }
    // 6. Modificar columnas.
    for p in &modificadas {
        let (a, b) = (p.antes, p.despues);
        let c = g.id(&b.nombre);
        match d {
            MySql | MariaDb => {
                if a.nombre == b.nombre {
                    v.push(format!("ALTER TABLE {t} MODIFY COLUMN {}", g.columna(b, false, &mut avisos)?));
                }
            }
            Postgres => {
                if a.generada != b.generada {
                    return Err(Error::NoSoportado { operacion: format!("cambiar la expresión de la columna generada «{}»", b.nombre), dialecto: d });
                }
                if a.tipo != b.tipo || a.intercalacion != b.intercalacion {
                    let tipo = b.tipo.sql(d);
                    let col = b.intercalacion.as_ref().map(|x| format!(" COLLATE {}", d.citar(x))).unwrap_or_default();
                    v.push(format!("ALTER TABLE {t} ALTER COLUMN {c} TYPE {tipo}{col} USING {c}::{tipo}"));
                }
                if a.nulable != b.nulable {
                    v.push(format!("ALTER TABLE {t} ALTER COLUMN {c} {} NOT NULL", if b.nulable { "DROP" } else { "SET" }));
                }
                if a.defecto != b.defecto {
                    v.push(match &b.defecto {
                        Some(x) => format!("ALTER TABLE {t} ALTER COLUMN {c} SET DEFAULT {x}"),
                        None => format!("ALTER TABLE {t} ALTER COLUMN {c} DROP DEFAULT"),
                    });
                }
                if a.autoincremento != b.autoincremento {
                    v.push(if b.autoincremento {
                        format!("ALTER TABLE {t} ALTER COLUMN {c} ADD GENERATED BY DEFAULT AS IDENTITY")
                    } else {
                        format!("ALTER TABLE {t} ALTER COLUMN {c} DROP IDENTITY")
                    });
                }
            }
            SqlServer => {
                if a.autoincremento != b.autoincremento || a.generada != b.generada {
                    return Err(Error::NoSoportado {
                        operacion: format!("cambiar IDENTITY o la expresión de la columna «{}»", b.nombre),
                        dialecto: d,
                    });
                }
                if a.tipo != b.tipo || a.nulable != b.nulable || a.intercalacion != b.intercalacion {
                    let col = b.intercalacion.as_ref().map(|x| format!(" COLLATE {x}")).unwrap_or_default();
                    v.push(format!(
                        "ALTER TABLE {t} ALTER COLUMN {c} {}{col} {}",
                        b.tipo.sql(d),
                        if b.nulable { "NULL" } else { "NOT NULL" }
                    ));
                }
                if a.defecto != b.defecto {
                    // La restricción DEFAULT tiene un nombre generado: se busca
                    // en la base de la tabla, con el nombre de antes (el
                    // cambio de nombre de la tabla es lo último) citado parte
                    // por parte: `OBJECT_ID('dbo.CRONUS S.A.$Item')` sin
                    // citar daría NULL.
                    let esquema = antes.tabla.esquema.clone().unwrap_or_else(|| "dbo".into());
                    let objeto = [antes.tabla.base.as_deref(), Some(esquema.as_str()), Some(antes.tabla.nombre.as_str())]
                        .into_iter()
                        .flatten()
                        .map(|x| d.citar(x))
                        .collect::<Vec<_>>()
                        .join(".");
                    v.push(format!(
                        "DECLARE @restriccion sysname = (SELECT dc.name FROM {} dc \
                         JOIN {} col ON col.default_object_id = dc.object_id \
                         WHERE dc.parent_object_id = OBJECT_ID({}) AND col.name = {});\n\
                         IF @restriccion IS NOT NULL EXEC('ALTER TABLE {} DROP CONSTRAINT ' + QUOTENAME(@restriccion))",
                        g.sys_sqlserver(&antes.tabla, "default_constraints"),
                        g.sys_sqlserver(&antes.tabla, "columns"),
                        d.literal_texto(&objeto),
                        d.literal_texto(&b.nombre),
                        t.replace('\'', "''")
                    ));
                    if let Some(x) = &b.defecto {
                        v.push(format!("ALTER TABLE {t} ADD DEFAULT {x} FOR {c}"));
                    }
                }
            }
            Sqlite => unreachable!("SQLite reconstruye la tabla"),
        }
    }
    // 7. Restricciones nuevas.
    if cambia_pk && !despues.clave_primaria.is_empty() {
        let pk = format!("PRIMARY KEY ({})", g.lista(&despues.clave_primaria));
        v.push(match &despues.nombre_clave_primaria {
            Some(n) => format!("ALTER TABLE {t} ADD CONSTRAINT {} {pk}", g.id(n)),
            None => format!("ALTER TABLE {t} ADD {pk}"),
        });
    }
    for (n, cols) in &unicas_nuevas {
        v.push(format!("ALTER TABLE {t} ADD {}", g.unica(n, cols)));
    }
    for (n, e) in &checks_nuevos {
        v.push(format!("ALTER TABLE {t} ADD {}", g.comprobacion(n, e)));
    }
    for f in &fks_nuevas {
        v.push(format!("ALTER TABLE {t} ADD {}", g.foranea(f)?));
    }
    // 8. Índices nuevos o cambiados.
    for i in despues.indices.iter().filter(|i| {
        !antes.indices.iter().any(|j| j.nombre == i.nombre && j.unico == i.unico && j.metodo == i.metodo && j.condicion == i.condicion && mapear_pares(&j.columnas, &pares) == i.columnas)
    }) {
        v.push(g.indice(&antes.tabla, i, &mut avisos)?);
    }
    // 9. Comentarios.
    for p in &pares {
        if p.antes.comentario != p.despues.comentario {
            match d {
                Postgres => v.push(format!(
                    "COMMENT ON COLUMN {t}.{} IS {}",
                    g.id(&p.despues.nombre),
                    p.despues.comentario.as_deref().map(|c| d.literal_texto(c)).unwrap_or_else(|| "NULL".into())
                )),
                MySql | MariaDb if p.antes.nombre == p.despues.nombre && !cambia_def(p) => {
                    v.push(format!("ALTER TABLE {t} MODIFY COLUMN {}", g.columna(p.despues, false, &mut avisos)?));
                }
                SqlServer => {
                    let esquema = antes.tabla.esquema.clone().unwrap_or_else(|| "dbo".into());
                    match (&p.antes.comentario, &p.despues.comentario) {
                        (_, Some(c)) => v.push(g.propiedad_sqlserver(&antes.tabla, Some(&p.despues.nombre), c, p.antes.comentario.is_some())),
                        (Some(_), None) => v.push(format!(
                            "EXEC {} @name = N'MS_Description', @level0type = N'SCHEMA', @level0name = {}, \
                             @level1type = N'TABLE', @level1name = {}, @level2type = N'COLUMN', @level2name = {}",
                            g.proc_sqlserver(&antes.tabla, "sp_dropextendedproperty"),
                            d.literal_texto(&esquema),
                            d.literal_texto(&antes.tabla.nombre),
                            d.literal_texto(&p.despues.nombre)
                        )),
                        (None, None) => {}
                    }
                }
                _ => {}
            }
        }
    }
    for n in &nuevas {
        if let Some(c) = &n.comentario {
            match d {
                Postgres => v.push(format!("COMMENT ON COLUMN {t}.{} IS {}", g.id(&n.nombre), d.literal_texto(c))),
                SqlServer => {
                    v.push(g.propiedad_sqlserver(&antes.tabla, Some(&n.nombre), c, false));
                }
                Sqlite => avisos.push("SQLite no guarda comentarios de columnas: se omiten".into()),
                _ => {}
            }
        }
    }
    if antes.comentario != despues.comentario {
        let c = despues.comentario.clone();
        match d {
            Postgres => v.push(format!(
                "COMMENT ON TABLE {t} IS {}",
                c.as_deref().map(|x| d.literal_texto(x)).unwrap_or_else(|| "NULL".into())
            )),
            MySql | MariaDb => v.push(format!("ALTER TABLE {t} COMMENT = {}", d.literal_texto(c.as_deref().unwrap_or("")))),
            SqlServer => {
                if let Some(x) = &c {
                    v.push(g.propiedad_sqlserver(&antes.tabla, None, x, antes.comentario.is_some()));
                }
            }
            Sqlite => avisos.push("SQLite no guarda comentarios de tablas: se omite".into()),
        }
    }
    if antes.opciones != despues.opciones {
        match d {
            MySql | MariaDb => {
                let nuevas: Vec<String> = despues
                    .opciones
                    .iter()
                    .filter(|o| !antes.opciones.contains(o))
                    .map(|(k, val)| if val.is_empty() { k.clone() } else { format!("{k}={val}") })
                    .collect();
                if !nuevas.is_empty() {
                    v.push(format!("ALTER TABLE {t} {}", nuevas.join(" ")));
                }
            }
            _ => avisos.push("Los cambios de opciones de la tabla no se aplican con ALTER TABLE en este motor".into()),
        }
    }
    // 10. Renombrar la tabla, lo último.
    if renombra_tabla {
        v.push(match d {
            MySql | MariaDb => format!("RENAME TABLE {t} TO {}", g.tabla(&despues.tabla)),
            SqlServer => format!(
                "EXEC {} {}, {}",
                g.proc_sqlserver(&antes.tabla, "sp_rename"),
                d.literal_texto(&antes.tabla.sin_base().sql(d)),
                d.literal_texto(&despues.tabla.nombre)
            ),
            _ => format!("ALTER TABLE {t} RENAME TO {}", g.id(&despues.tabla.nombre)),
        });
    }
    if !d.ddl_transaccional() && v.len() > 1 {
        avisos.push(format!("En {d} el DDL no es transaccional: si una sentencia falla, las anteriores ya se habrán aplicado"));
    }
    Ok(ScriptDdl { sentencias: v, avisos, destructivo })
}

/// Columnas de `antes` con los nombres nuevos (las borradas se quedan
/// como estaban).
fn mapear(v: &[String], pares: &[ParCol]) -> Vec<String> {
    v.iter()
        .map(|c| pares.iter().find(|p| &p.antes.nombre == c).map(|p| p.despues.nombre.clone()).unwrap_or_else(|| c.clone()))
        .collect()
}

fn mapear_pares(v: &[(String, bool)], pares: &[ParCol]) -> Vec<(String, bool)> {
    v.iter()
        .map(|(c, desc)| (pares.iter().find(|p| &p.antes.nombre == c).map(|p| p.despues.nombre.clone()).unwrap_or_else(|| c.clone()), *desc))
        .collect()
}

/// Reconstrucción de una tabla en SQLite (receta oficial de 12 pasos).
fn reconstruir_sqlite(
    g: &Ddl,
    antes: &DefinicionTabla,
    despues: &DefinicionTabla,
    pares: &[ParCol],
    mut avisos: Vec<String>,
    destructivo: bool,
) -> Result<ScriptDdl> {
    let temporal = RefTabla { base: None, esquema: despues.tabla.esquema.clone(), nombre: format!("{}__nueva", despues.tabla.nombre) };
    let mut v = vec!["PRAGMA foreign_keys = OFF".to_string(), "BEGIN".to_string()];
    let mut def_tmp = despues.clone();
    def_tmp.indices.clear();
    def_tmp.comentario = None;
    for c in &mut def_tmp.columnas {
        c.comentario = None;
    }
    let crear = g.crear(&def_tmp, Some(&temporal))?;
    v.extend(crear.sentencias);
    avisos.extend(crear.avisos);
    // Copiar los datos de las columnas que siguen (menos las generadas).
    let copiar: Vec<&ParCol> = pares.iter().filter(|p| p.despues.generada.is_none() && p.antes.generada.is_none()).collect();
    if !copiar.is_empty() {
        let destino = copiar.iter().map(|p| g.id(&p.despues.nombre)).collect::<Vec<_>>().join(", ");
        let origen = copiar.iter().map(|p| g.id(&p.antes.nombre)).collect::<Vec<_>>().join(", ");
        v.push(format!("INSERT INTO {} ({destino}) SELECT {origen} FROM {}", g.tabla(&temporal), g.tabla(&antes.tabla)));
    }
    v.push(format!("DROP TABLE {}", g.tabla(&antes.tabla)));
    v.push(format!("ALTER TABLE {} RENAME TO {}", g.tabla(&temporal), g.id(&despues.tabla.nombre)));
    for i in &despues.indices {
        v.push(g.indice(&despues.tabla, i, &mut avisos)?);
    }
    v.push("PRAGMA foreign_key_check".into());
    v.push("COMMIT".into());
    v.push("PRAGMA foreign_keys = ON".into());
    avisos.insert(
        0,
        format!(
            "SQLite no permite este cambio con ALTER TABLE: se reconstruirá «{}» (tabla nueva, copia de los datos, borrado \
             de la antigua y cambio de nombre). El script lleva su propia transacción: ejecútelo tal cual",
            despues.tabla.nombre
        ),
    );
    avisos.push("Los disparadores y vistas que usen la tabla hay que volver a crearlos si se pierden".into());
    Ok(ScriptDdl { sentencias: v, avisos, destructivo })
}

/// DROP TABLE.
pub fn borrar_tabla(dialecto: Dialecto, tabla: &RefTabla, cascada: bool) -> ScriptDdl {
    let mut avisos = vec![format!("Se borrará la tabla «{}» con todos sus datos", tabla.nombre)];
    let mut s = format!("DROP TABLE {}", tabla.sql(dialecto));
    if cascada {
        match dialecto {
            Dialecto::Postgres => s.push_str(" CASCADE"),
            _ => avisos.push(format!(
                "{dialecto} no borra en cascada las claves foráneas que apuntan a la tabla: si las hay, quítelas antes"
            )),
        }
    }
    if !dialecto.ddl_transaccional() {
        avisos.push(format!("En {dialecto} no se puede deshacer"));
    }
    ScriptDdl { sentencias: vec![s], avisos, destructivo: true }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(n: &str, tipo: TipoColumna) -> DefColumna {
        DefColumna {
            nombre: n.into(),
            tipo,
            nulable: true,
            defecto: None,
            autoincremento: false,
            comentario: None,
            generada: None,
            intercalacion: None,
            nombre_original: Some(n.into()),
        }
    }

    fn clientes(esquema: Option<&str>) -> DefinicionTabla {
        let mut id = col("id", TipoColumna::Entero32);
        id.nulable = false;
        id.autoincremento = true;
        let mut nombre = col("nombre", TipoColumna::Texto { longitud: Some(80) });
        nombre.nulable = false;
        nombre.comentario = Some("Nombre completo".into());
        let mut alta = col("alta", TipoColumna::FechaHora);
        alta.defecto = Some("CURRENT_TIMESTAMP".into());
        DefinicionTabla {
            tabla: RefTabla::new(esquema, "clientes"),
            columnas: vec![id, nombre, col("email", TipoColumna::Texto { longitud: Some(120) }), col("activo", TipoColumna::Booleano), alta],
            clave_primaria: vec!["id".into()],
            nombre_clave_primaria: Some("clientes_pk".into()),
            unicas: vec![(Some("clientes_email_uq".into()), vec!["email".into()])],
            comprobaciones: vec![(Some("nombre_no_vacio".into()), "nombre <> ''".into())],
            foraneas: vec![],
            indices: vec![DefIndice { nombre: "idx_clientes_nombre".into(), columnas: vec![("nombre".into(), false)], unico: false, metodo: None, condicion: None }],
            comentario: Some("Clientes de la tienda".into()),
            opciones: vec![],
        }
    }

    #[test]
    fn tipos_por_dialecto() {
        use Dialecto::*;
        use TipoColumna as T;
        let casos: &[(T, [&str; 5])] = &[
            (T::Booleano, ["tinyint(1)", "tinyint(1)", "boolean", "integer", "bit"]),
            (T::Entero64, ["bigint", "bigint", "bigint", "integer", "bigint"]),
            (T::Decimal { precision: 10, escala: 2 }, ["decimal(10,2)", "decimal(10,2)", "numeric(10,2)", "numeric", "decimal(10,2)"]),
            (T::Texto { longitud: Some(80) }, ["varchar(80)", "varchar(80)", "varchar(80)", "text", "nvarchar(80)"]),
            (T::TextoLargo, ["longtext", "longtext", "text", "text", "nvarchar(max)"]),
            (T::Binario { longitud: None }, ["longblob", "longblob", "bytea", "blob", "varbinary(max)"]),
            (T::FechaHora, ["datetime(6)", "datetime(6)", "timestamp", "text", "datetime2"]),
            (T::FechaHoraZona, ["timestamp", "timestamp", "timestamptz", "text", "datetimeoffset"]),
            (T::Uuid, ["char(36)", "uuid", "uuid", "text", "uniqueidentifier"]),
            (T::Json, ["json", "json", "jsonb", "text", "nvarchar(max)"]),
        ];
        for (t, esperados) in casos {
            for (d, e) in [MySql, MariaDb, Postgres, Sqlite, SqlServer].into_iter().zip(esperados) {
                assert_eq!(t.sql(d), *e, "{t:?} en {d}");
            }
        }
        assert_eq!(T::Nativo("int4range".into()).sql(Postgres), "int4range");
    }

    #[test]
    fn tipos_desde_el_servidor() {
        use Dialecto::*;
        use TipoColumna as T;
        for (d, s, t) in [
            (MySql, "tinyint(1)", T::Booleano),
            (MySql, "int(11) unsigned", T::Entero32),
            (MySql, "varchar(80)", T::Texto { longitud: Some(80) }),
            (MySql, "decimal(10,2)", T::Decimal { precision: 10, escala: 2 }),
            (MySql, "timestamp", T::FechaHoraZona),
            (MySql, "datetime(6)", T::FechaHora),
            (Postgres, "character varying(30)", T::Texto { longitud: Some(30) }),
            (Postgres, "timestamp with time zone", T::FechaHoraZona),
            (Postgres, "timestamp without time zone", T::FechaHora),
            (Postgres, "int4", T::Entero32),
            (Postgres, "jsonb", T::Json),
            (Postgres, "bytea", T::Binario { longitud: None }),
            (Postgres, "double precision", T::Real64),
            (Sqlite, "INTEGER", T::Entero64),
            (Sqlite, "TEXT", T::TextoLargo),
            (Sqlite, "REAL", T::Real64),
            (SqlServer, "nvarchar(max)", T::TextoLargo),
            (SqlServer, "bit", T::Booleano),
            (SqlServer, "uniqueidentifier", T::Uuid),
            (SqlServer, "datetimeoffset", T::FechaHoraZona),
            (Postgres, "geometry(Point,4326)", T::Nativo("geometry(Point,4326)".into())),
        ] {
            assert_eq!(TipoColumna::desde_servidor(d, s), t, "{s} en {d}");
        }
        // Ida y vuelta de lo que se puede representar en cada motor.
        for d in Dialecto::TODOS {
            for t in [T::Entero16, T::Entero64, T::Texto { longitud: Some(40) }, T::Fecha, T::Json, T::Uuid] {
                let ida = t.sql(d);
                let vuelta = TipoColumna::desde_servidor(d, &ida);
                if d != Sqlite && !(d == MySql && t == T::Uuid) && !(d == SqlServer && t == T::Json) {
                    assert_eq!(vuelta, t, "{ida} en {d}");
                }
            }
        }
    }

    #[test]
    fn crear_en_cada_dialecto() {
        let pg = crear_tabla(Dialecto::Postgres, &clientes(Some("public"))).unwrap();
        assert_eq!(
            pg.sentencias[0],
            "CREATE TABLE public.clientes (\n  id integer GENERATED BY DEFAULT AS IDENTITY NOT NULL,\n  nombre varchar(80) NOT NULL,\n  \
             email varchar(120),\n  activo boolean,\n  alta timestamp DEFAULT CURRENT_TIMESTAMP,\n  CONSTRAINT clientes_pk PRIMARY KEY (id),\n  \
             CONSTRAINT clientes_email_uq UNIQUE (email),\n  CONSTRAINT nombre_no_vacio CHECK (nombre <> '')\n)"
        );
        assert_eq!(pg.sentencias[1], "CREATE INDEX idx_clientes_nombre ON public.clientes (nombre)");
        assert!(pg.sentencias.contains(&"COMMENT ON TABLE public.clientes IS 'Clientes de la tienda'".to_string()));
        assert!(pg.sentencias.contains(&"COMMENT ON COLUMN public.clientes.nombre IS 'Nombre completo'".to_string()));
        let my = crear_tabla(Dialecto::MySql, &clientes(None)).unwrap();
        assert!(my.sentencias[0].contains("id int AUTO_INCREMENT NOT NULL"), "{}", my.sentencias[0]);
        assert!(my.sentencias[0].contains("nombre varchar(80) NOT NULL COMMENT 'Nombre completo'"));
        assert!(my.sentencias[0].ends_with(") COMMENT='Clientes de la tienda'"));
        let sq = crear_tabla(Dialecto::Sqlite, &clientes(None)).unwrap();
        assert!(sq.sentencias[0].contains("id INTEGER PRIMARY KEY NOT NULL"), "{}", sq.sentencias[0]);
        assert!(!sq.sentencias[0].contains("CONSTRAINT clientes_pk"));
        assert!(sq.avisos.iter().any(|a| a.contains("comentarios")));
        let ms = crear_tabla(Dialecto::SqlServer, &clientes(Some("dbo"))).unwrap();
        assert!(ms.sentencias[0].contains("id int IDENTITY(1,1) NOT NULL"));
        assert!(ms.sentencias[0].contains("email nvarchar(120) NULL"));
        assert!(ms.sentencias.iter().any(|s| s.starts_with("EXEC sp_addextendedproperty") && s.contains("@level2name = N'nombre'") || s.contains("@level2name = 'nombre'")));
        // Todo lo que genera lo entiende el analizador (salvo EXEC y COMMENT).
        for d in Dialecto::TODOS {
            let s = crear_tabla(d, &clientes(None)).unwrap();
            assert!(sqlparser::parser::Parser::parse_sql(d.analizador().as_ref(), &s.sentencias[0]).is_ok(), "{d}: {}", s.sentencias[0]);
        }
    }

    #[test]
    fn crear_con_foraneas_e_indices() {
        let mut def = clientes(None);
        def.tabla = RefTabla::new(None, "pedidos");
        def.columnas.push(col("cliente_id", TipoColumna::Entero32));
        def.foraneas.push(DefForanea {
            nombre: Some("pedidos_cliente_fk".into()),
            columnas: vec!["cliente_id".into()],
            destino: RefTabla::new(Some("public"), "clientes"),
            columnas_destino: vec!["id".into()],
            al_borrar: AccionReferencial::Cascada,
            al_actualizar: AccionReferencial::Restringir,
        });
        def.indices.push(DefIndice {
            nombre: "idx_activos".into(),
            columnas: vec![("alta".into(), true)],
            unico: false,
            metodo: Some("btree".into()),
            condicion: Some("activo".into()),
        });
        let pg = crear_tabla(Dialecto::Postgres, &def).unwrap();
        assert!(pg.sentencias[0].contains("CONSTRAINT pedidos_cliente_fk FOREIGN KEY (cliente_id) REFERENCES public.clientes (id) ON DELETE CASCADE ON UPDATE RESTRICT"));
        assert!(pg.sentencias.contains(&"CREATE INDEX idx_activos ON pedidos USING btree (alta DESC) WHERE activo".to_string()));
        let ms = crear_tabla(Dialecto::SqlServer, &def).unwrap();
        assert!(ms.sentencias[0].contains("ON UPDATE NO ACTION"));
        assert!(matches!(crear_tabla(Dialecto::MySql, &def), Err(Error::NoSoportado { .. })));
        let sq = crear_tabla(Dialecto::Sqlite, &def).unwrap();
        assert!(sq.sentencias[0].contains("REFERENCES clientes (id)"));
        def.foraneas[0].al_borrar = AccionReferencial::PonerDefecto;
        def.indices.pop();
        assert!(matches!(crear_tabla(Dialecto::MariaDb, &def), Err(Error::NoSoportado { .. })));
    }

    #[test]
    fn definiciones_invalidas() {
        let mut d = clientes(None);
        d.columnas.clear();
        assert!(matches!(crear_tabla(Dialecto::Postgres, &d), Err(Error::Invalido(_))));
        let mut d = clientes(None);
        d.columnas.push(col("ID", TipoColumna::Entero32));
        assert!(crear_tabla(Dialecto::Postgres, &d).is_err());
        let mut d = clientes(None);
        d.clave_primaria = vec!["nada".into()];
        assert!(crear_tabla(Dialecto::Postgres, &d).is_err());
        let mut d = clientes(None);
        d.columnas[1].autoincremento = true;
        assert!(crear_tabla(Dialecto::MySql, &d).is_err());
        let mut d = clientes(None);
        d.clave_primaria = vec!["id".into(), "email".into()];
        assert!(crear_tabla(Dialecto::Sqlite, &d).is_err());
    }

    fn cambiar(f: impl Fn(&mut DefinicionTabla)) -> (DefinicionTabla, DefinicionTabla) {
        let antes = clientes(Some("public"));
        let mut despues = antes.clone();
        f(&mut despues);
        (antes, despues)
    }

    #[test]
    fn alterar_columnas() {
        let (a, b) = cambiar(|d| {
            d.columnas[2].nombre = "correo".into();
            d.unicas[0].1 = vec!["correo".into()];
            d.columnas.retain(|c| c.nombre != "activo");
            let mut nueva = col("telefono", TipoColumna::Texto { longitud: Some(20) });
            nueva.nombre_original = None;
            d.columnas.push(nueva);
            d.columnas[1].tipo = TipoColumna::Texto { longitud: Some(40) };
        });
        let pg = alterar_tabla(Dialecto::Postgres, &a, &b).unwrap();
        assert_eq!(
            pg.sentencias,
            vec![
                "ALTER TABLE public.clientes RENAME COLUMN email TO correo",
                "ALTER TABLE public.clientes DROP COLUMN activo",
                "ALTER TABLE public.clientes ADD COLUMN telefono varchar(20)",
                "ALTER TABLE public.clientes ALTER COLUMN nombre TYPE varchar(40) USING nombre::varchar(40)",
            ]
        );
        assert!(pg.destructivo);
        assert!(pg.avisos.iter().any(|x| x.contains("activo")));
        assert!(pg.avisos.iter().any(|x| x.contains("nombre") && x.contains("varchar(40)")));
        let my = alterar_tabla(Dialecto::MySql, &a, &b).unwrap();
        assert!(my.sentencias.contains(&"ALTER TABLE public.clientes MODIFY COLUMN nombre varchar(40) NOT NULL COMMENT 'Nombre completo'".to_string()), "{:?}", my.sentencias);
        assert!(my.avisos.iter().any(|x| x.contains("no es transaccional")));
        let ms = alterar_tabla(Dialecto::SqlServer, &a, &b).unwrap();
        // PUBLIC es reservada en SQL Server: se cita.
        assert!(ms.sentencias.contains(&"EXEC sp_rename '[public].clientes.email', 'correo', 'COLUMN'".to_string()), "{:?}", ms.sentencias);
        assert!(ms.sentencias.contains(&"ALTER TABLE [public].clientes ADD telefono nvarchar(20) NULL".to_string()));
        assert!(ms.sentencias.contains(&"ALTER TABLE [public].clientes ALTER COLUMN nombre nvarchar(40) NOT NULL".to_string()));
    }

    #[test]
    fn alterar_restricciones_e_indices() {
        let (a, b) = cambiar(|d| {
            d.unicas.clear();
            d.comprobaciones.push((None, "length(email) > 3".into()));
            d.clave_primaria = vec!["id".into(), "email".into()];
            d.indices[0].unico = true;
            d.tabla.nombre = "socios".into();
        });
        let pg = alterar_tabla(Dialecto::Postgres, &a, &b).unwrap();
        assert_eq!(
            pg.sentencias,
            vec![
                "DROP INDEX public.idx_clientes_nombre",
                "ALTER TABLE public.clientes DROP CONSTRAINT clientes_email_uq",
                "ALTER TABLE public.clientes DROP CONSTRAINT clientes_pk",
                "ALTER TABLE public.clientes ADD CONSTRAINT clientes_pk PRIMARY KEY (id, email)",
                "ALTER TABLE public.clientes ADD CHECK (length(email) > 3)",
                "CREATE UNIQUE INDEX idx_clientes_nombre ON public.clientes (nombre)",
                "ALTER TABLE public.clientes RENAME TO socios",
            ]
        );
        let my = alterar_tabla(Dialecto::MySql, &a, &b).unwrap();
        assert!(my.sentencias.contains(&"ALTER TABLE public.clientes DROP INDEX clientes_email_uq".to_string()));
        assert!(my.sentencias.contains(&"ALTER TABLE public.clientes DROP PRIMARY KEY".to_string()));
        assert!(my.sentencias.contains(&"RENAME TABLE public.clientes TO public.socios".to_string()));
        // Sin nombre no se puede quitar.
        let (mut a, b) = cambiar(|d| d.unicas.clear());
        a.unicas[0].0 = None;
        assert!(matches!(alterar_tabla(Dialecto::Postgres, &a, &b), Err(Error::Invalido(_))));
        // Sin cambios: nada.
        let (a, b) = cambiar(|_| {});
        for d in Dialecto::TODOS {
            assert!(alterar_tabla(d, &a, &b).unwrap().sentencias.is_empty(), "{d}");
        }
    }

    #[test]
    fn sqlite_reconstruye_cuando_hace_falta() {
        // Añadir una columna sencilla y renombrar: ALTER normal.
        let (a, b) = cambiar(|d| {
            d.columnas[2].nombre = "correo".into();
            d.unicas[0].1 = vec!["correo".into()];
            let mut n = col("notas", TipoColumna::TextoLargo);
            n.nombre_original = None;
            d.columnas.push(n);
        });
        let s = alterar_tabla(Dialecto::Sqlite, &a, &b).unwrap();
        assert_eq!(s.sentencias, vec![
            "ALTER TABLE public.clientes RENAME COLUMN email TO correo",
            "ALTER TABLE public.clientes ADD COLUMN notas text",
        ]);
        // Cambiar el tipo: reconstrucción.
        let (mut a, mut b) = cambiar(|d| d.columnas[3].tipo = TipoColumna::Texto { longitud: Some(5) });
        a.tabla.esquema = None;
        b.tabla.esquema = None;
        b.columnas[2].nombre = "correo".into();
        b.unicas[0].1 = vec!["correo".into()];
        let s = alterar_tabla(Dialecto::Sqlite, &a, &b).unwrap();
        assert_eq!(s.sentencias[0], "PRAGMA foreign_keys = OFF");
        assert_eq!(s.sentencias[1], "BEGIN");
        assert!(s.sentencias[2].starts_with("CREATE TABLE clientes__nueva ("));
        assert_eq!(
            s.sentencias[3],
            "INSERT INTO clientes__nueva (id, nombre, correo, activo, alta) SELECT id, nombre, email, activo, alta FROM clientes"
        );
        assert_eq!(s.sentencias[4], "DROP TABLE clientes");
        assert_eq!(s.sentencias[5], "ALTER TABLE clientes__nueva RENAME TO clientes");
        assert_eq!(s.sentencias[6], "CREATE INDEX idx_clientes_nombre ON clientes (nombre)");
        assert_eq!(&s.sentencias[7..], &["PRAGMA foreign_key_check", "COMMIT", "PRAGMA foreign_keys = ON"]);
        assert!(s.avisos[0].contains("reconstruirá"));
        for x in s.sentencias.iter().filter(|x| !x.starts_with("PRAGMA")) {
            assert!(sqlparser::parser::Parser::parse_sql(Dialecto::Sqlite.analizador().as_ref(), x).is_ok(), "{x}");
        }
    }

    #[test]
    fn postgres_nulos_defectos_e_identidad() {
        let (a, b) = cambiar(|d| {
            d.columnas[2].nulable = false;
            d.columnas[2].defecto = Some("''".into());
            d.columnas[0].autoincremento = false;
            d.columnas[4].defecto = None;
            d.comentario = None;
        });
        let s = alterar_tabla(Dialecto::Postgres, &a, &b).unwrap();
        assert_eq!(
            s.sentencias,
            vec![
                "ALTER TABLE public.clientes ALTER COLUMN id DROP IDENTITY",
                "ALTER TABLE public.clientes ALTER COLUMN email SET NOT NULL",
                "ALTER TABLE public.clientes ALTER COLUMN email SET DEFAULT ''",
                "ALTER TABLE public.clientes ALTER COLUMN alta DROP DEFAULT",
                "COMMENT ON TABLE public.clientes IS NULL",
            ]
        );
        let ms = alterar_tabla(Dialecto::SqlServer, &a, &b);
        assert!(matches!(ms, Err(Error::NoSoportado { .. })));
    }

    #[test]
    fn borrar() {
        let s = borrar_tabla(Dialecto::Postgres, &RefTabla::new(Some("public"), "pedidos"), true);
        assert_eq!(s.sentencias, vec!["DROP TABLE public.pedidos CASCADE"]);
        assert!(s.destructivo);
        let s = borrar_tabla(Dialecto::MySql, &RefTabla::new(None, "order"), true);
        assert_eq!(s.sentencias, vec!["DROP TABLE `order`"]);
        assert!(s.avisos.len() >= 2);
        assert_eq!(s.texto(), "DROP TABLE `order`;\n");
    }
}
