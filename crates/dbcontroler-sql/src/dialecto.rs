//! Dialectos SQL y lo que los distingue: citado de identificadores, forma de
//! limitar filas, separadores de lote, palabras clave y funciones.

use std::fmt;

use serde::{Deserialize, Serialize};
use sqlparser::dialect::{Dialect as DialectoParser, MsSqlDialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect};

/// Dialecto de un motor. MariaDB se separa de MySQL porque tiene funciones,
/// secuencias y `RETURNING` propios, aunque el analizador sea el mismo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dialecto {
    MySql,
    MariaDb,
    Postgres,
    Sqlite,
    SqlServer,
}

/// Cómo se limitan las filas de un SELECT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormaLimite {
    /// `LIMIT n OFFSET m` (MySQL, MariaDB, PostgreSQL, SQLite).
    LimitOffset,
    /// `TOP (n)` o, con desplazamiento, `OFFSET m ROWS FETCH NEXT n ROWS ONLY`
    /// (SQL Server; esta última exige `ORDER BY`).
    TopOffsetFetch,
}

/// Familia de una función, para agruparlas en el autocompletado y en el
/// constructor visual.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FamiliaFuncion {
    Agregado,
    Texto,
    Numerica,
    FechaHora,
    Conversion,
    Condicional,
    Json,
    Ventana,
    Sistema,
}

/// Función conocida de un dialecto.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FuncionSql {
    /// Nombre tal como se escribe (`COUNT`, `date_trunc`…).
    pub nombre: &'static str,
    /// Firma para mostrar: `COUNT(expresión)`.
    pub firma: &'static str,
    /// Descripción breve en español.
    pub descripcion: &'static str,
    pub familia: FamiliaFuncion,
}

impl Dialecto {
    /// Todos, en el orden en que se muestran.
    pub const TODOS: [Dialecto; 5] =
        [Dialecto::MySql, Dialecto::MariaDb, Dialecto::Postgres, Dialecto::Sqlite, Dialecto::SqlServer];

    /// Nombre para mostrar.
    pub fn nombre(self) -> &'static str {
        match self {
            Dialecto::MySql => "MySQL",
            Dialecto::MariaDb => "MariaDB",
            Dialecto::Postgres => "PostgreSQL",
            Dialecto::Sqlite => "SQLite",
            Dialecto::SqlServer => "SQL Server",
        }
    }

    /// Dialecto equivalente del analizador `sqlparser`.
    pub fn analizador(self) -> Box<dyn DialectoParser> {
        match self {
            Dialecto::MySql | Dialecto::MariaDb => Box::new(MySqlDialect {}),
            Dialecto::Postgres => Box::new(PostgreSqlDialect {}),
            Dialecto::Sqlite => Box::new(SQLiteDialect {}),
            Dialecto::SqlServer => Box::new(MsSqlDialect {}),
        }
    }

    /// Comillas de apertura y cierre de los identificadores.
    pub fn comillas(self) -> (char, char) {
        match self {
            Dialecto::MySql | Dialecto::MariaDb => ('`', '`'),
            Dialecto::Postgres | Dialecto::Sqlite => ('"', '"'),
            Dialecto::SqlServer => ('[', ']'),
        }
    }

    /// Cita un identificador siempre, duplicando la comilla de cierre si
    /// aparece dentro.
    pub fn citar(self, identificador: &str) -> String {
        let (a, c) = self.comillas();
        let mut s = String::with_capacity(identificador.len() + 2);
        s.push(a);
        for ch in identificador.chars() {
            if ch == c {
                s.push(c);
            }
            s.push(ch);
        }
        s.push(c);
        s
    }

    /// Cita un identificador solo si hace falta (mayúsculas en PostgreSQL,
    /// espacios, caracteres no ASCII, palabra reservada…). Es lo que usa el
    /// SQL generado para que se lea como lo escribiría una persona.
    pub fn citar_si_hace_falta(self, identificador: &str) -> String {
        let mut caracteres = identificador.chars();
        let simple = match caracteres.next() {
            Some(p) if p == '_' || p.is_ascii_alphabetic() => {
                identificador.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
            }
            _ => false,
        };
        let respeta_caso = match self {
            Dialecto::Postgres => !identificador.chars().any(|c| c.is_ascii_uppercase()),
            _ => true,
        };
        if simple && respeta_caso && !self.es_reservada(identificador) {
            identificador.to_string()
        } else {
            self.citar(identificador)
        }
    }

    /// Nombre calificado `esquema.objeto` (o solo el objeto) citando cada
    /// parte si hace falta.
    pub fn calificado(self, esquema: Option<&str>, nombre: &str) -> String {
        match esquema {
            Some(e) if !e.is_empty() => format!("{}.{}", self.citar_si_hace_falta(e), self.citar_si_hace_falta(nombre)),
            _ => self.citar_si_hace_falta(nombre),
        }
    }

    /// Nombre calificado con la base a la que pertenece el objeto. Solo SQL
    /// Server escribe la base (`CONTABILIDAD.dbo.Pedidos`, o `CONTABILIDAD..Pedidos`
    /// sin esquema); cada parte se cita por separado, así que un punto
    /// dentro de un nombre nunca se confunde con un separador. En MySQL y
    /// MariaDB la base es el esquema; en PostgreSQL solo vale la base de
    /// la sesión, y en SQLite las bases adjuntas son esquemas: en ellos se
    /// ignora y queda como [`Dialecto::calificado`].
    pub fn calificado_en_base(self, base: Option<&str>, esquema: Option<&str>, nombre: &str) -> String {
        match base.filter(|b| !b.is_empty()) {
            Some(b) if self == Dialecto::SqlServer => format!(
                "{}.{}.{}",
                self.citar_si_hace_falta(b),
                esquema.filter(|e| !e.is_empty()).map(|e| self.citar_si_hace_falta(e)).unwrap_or_default(),
                self.citar_si_hace_falta(nombre)
            ),
            _ => self.calificado(esquema, nombre),
        }
    }

    /// Literal de texto con las comillas simples duplicadas (y `N'…'` en SQL
    /// Server si hay caracteres no ASCII).
    pub fn literal_texto(self, texto: &str) -> String {
        let escapado = texto.replace('\'', "''");
        let escapado = match self {
            // En MySQL y MariaDB la barra invertida escapa dentro de '…'. Con
            // NO_BACKSLASH_ESCAPES no: quien ejecute estos literales debe
            // quitar ese modo (los volcados y la exportación a INSERT
            // empiezan con SET SESSION sql_mode = REPLACE(…)).
            Dialecto::MySql | Dialecto::MariaDb => escapado.replace('\\', "\\\\"),
            _ => escapado,
        };
        if self == Dialecto::SqlServer && !texto.is_ascii() {
            format!("N'{escapado}'")
        } else {
            format!("'{escapado}'")
        }
    }

    /// Forma de limitar filas.
    pub fn forma_limite(self) -> FormaLimite {
        match self {
            Dialecto::SqlServer => FormaLimite::TopOffsetFetch,
            _ => FormaLimite::LimitOffset,
        }
    }

    /// Marcador de parámetro posicional `n` (empieza en 1) para consultas
    /// preparadas: `?` en MySQL, MariaDB y SQLite; `$n` en PostgreSQL;
    /// `@Pn` en SQL Server (tiberius).
    pub fn parametro(self, n: usize) -> String {
        match self {
            Dialecto::MySql | Dialecto::MariaDb | Dialecto::Sqlite => "?".to_string(),
            Dialecto::Postgres => format!("${n}"),
            Dialecto::SqlServer => format!("@P{n}"),
        }
    }

    /// ¿Admite `RETURNING` en INSERT, UPDATE y DELETE?
    pub fn tiene_returning(self) -> bool {
        matches!(self, Dialecto::Postgres | Dialecto::Sqlite | Dialecto::MariaDb)
    }

    /// ¿Los DDL se pueden deshacer dentro de una transacción?
    pub fn ddl_transaccional(self) -> bool {
        matches!(self, Dialecto::Postgres | Dialecto::Sqlite | Dialecto::SqlServer)
    }

    /// ¿Es una palabra reservada de este dialecto (sin distinguir mayúsculas)?
    pub fn es_reservada(self, palabra: &str) -> bool {
        let p = palabra.to_ascii_uppercase();
        RESERVADAS_COMUNES.contains(&p.as_str())
            || match self {
                Dialecto::MySql | Dialecto::MariaDb => RESERVADAS_MYSQL.contains(&p.as_str()),
                Dialecto::Postgres => RESERVADAS_POSTGRES.contains(&p.as_str()),
                Dialecto::Sqlite => RESERVADAS_SQLITE.contains(&p.as_str()),
                Dialecto::SqlServer => RESERVADAS_SQLSERVER.contains(&p.as_str()),
            }
    }

    /// Palabras clave que ofrece el autocompletado (en mayúsculas).
    pub fn palabras_clave(self) -> Vec<&'static str> {
        let propias: &[&str] = match self {
            Dialecto::MySql => CLAVE_MYSQL,
            Dialecto::MariaDb => CLAVE_MARIADB,
            Dialecto::Postgres => CLAVE_POSTGRES,
            Dialecto::Sqlite => CLAVE_SQLITE,
            Dialecto::SqlServer => CLAVE_SQLSERVER,
        };
        let mut v: Vec<&'static str> = CLAVE_COMUNES.iter().chain(propias).copied().collect();
        if self == Dialecto::MariaDb {
            v.extend_from_slice(CLAVE_MYSQL);
        }
        if self != Dialecto::SqlServer {
            v.extend_from_slice(&["LIMIT", "OFFSET"]);
        }
        if matches!(self, Dialecto::Postgres | Dialecto::Sqlite) {
            v.extend_from_slice(&["NULLS FIRST", "NULLS LAST"]);
        }
        if self != Dialecto::MySql && self != Dialecto::MariaDb {
            v.push("FULL JOIN");
        }
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Funciones conocidas del dialecto con firma y descripción en español.
    pub fn funciones(self) -> &'static [FuncionSql] {
        use std::sync::LazyLock;
        fn unir(propias: &[FuncionSql]) -> Vec<FuncionSql> {
            let mut v: Vec<FuncionSql> = FUNCIONES_COMUNES.iter().chain(propias).cloned().collect();
            v.sort_by(|a, b| a.nombre.cmp(b.nombre));
            v
        }
        static MYSQL: LazyLock<Vec<FuncionSql>> = LazyLock::new(|| unir(FUNCIONES_MYSQL));
        static MARIADB: LazyLock<Vec<FuncionSql>> = LazyLock::new(|| {
            let mut v = unir(FUNCIONES_MYSQL);
            v.extend_from_slice(FUNCIONES_MARIADB);
            v.sort_by(|a, b| a.nombre.cmp(b.nombre));
            v
        });
        static POSTGRES: LazyLock<Vec<FuncionSql>> = LazyLock::new(|| unir(FUNCIONES_POSTGRES));
        static SQLITE: LazyLock<Vec<FuncionSql>> = LazyLock::new(|| unir(FUNCIONES_SQLITE));
        static SQLSERVER: LazyLock<Vec<FuncionSql>> = LazyLock::new(|| unir(FUNCIONES_SQLSERVER));
        match self {
            Dialecto::MySql => &MYSQL,
            Dialecto::MariaDb => &MARIADB,
            Dialecto::Postgres => &POSTGRES,
            Dialecto::Sqlite => &SQLITE,
            Dialecto::SqlServer => &SQLSERVER,
        }
    }

    /// Función conocida por nombre (sin distinguir mayúsculas).
    pub fn funcion(self, nombre: &str) -> Option<&'static FuncionSql> {
        self.funciones().iter().find(|f| f.nombre.eq_ignore_ascii_case(nombre))
    }

    /// Literal booleano: `TRUE`/`FALSE` donde existe el tipo o el alias,
    /// `1`/`0` en SQLite (por compatibilidad con versiones antiguas) y en
    /// SQL Server (tipo `bit`).
    pub fn literal_booleano(self, valor: bool) -> &'static str {
        match (self, valor) {
            (Dialecto::Sqlite | Dialecto::SqlServer, true) => "1",
            (Dialecto::Sqlite | Dialecto::SqlServer, false) => "0",
            (_, true) => "TRUE",
            (_, false) => "FALSE",
        }
    }

    /// Concatenación de textos: `CONCAT(a, b)` en MySQL y MariaDB, `a + b`
    /// en SQL Server y `a || b` en el resto.
    pub fn concatenar(self, partes: &[&str]) -> String {
        match self {
            Dialecto::MySql | Dialecto::MariaDb => format!("CONCAT({})", partes.join(", ")),
            Dialecto::SqlServer => partes.join(" + "),
            _ => partes.join(" || "),
        }
    }

    /// Separador de lotes de script propio del dialecto: `GO` en SQL Server.
    pub fn separador_lotes(self) -> Option<&'static str> {
        match self {
            Dialecto::SqlServer => Some("GO"),
            _ => None,
        }
    }
}

impl fmt::Display for Dialecto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.nombre())
    }
}

/// Reservadas en todos los dialectos (subconjunto que obliga a citar).
const RESERVADAS_COMUNES: &[&str] = &[
    "ALL", "ALTER", "AND", "AS", "ASC", "BETWEEN", "BY", "CASE", "CHECK", "COLUMN", "CONSTRAINT", "CREATE",
    "CROSS", "DEFAULT", "DELETE", "DESC", "DISTINCT", "DROP", "ELSE", "END", "EXISTS", "FOREIGN", "FROM", "FULL",
    "GROUP", "HAVING", "IN", "INDEX", "INNER", "INSERT", "INTO", "IS", "JOIN", "KEY", "LEFT", "LIKE", "LIMIT",
    "NOT", "NULL", "ON", "OR", "ORDER", "OUTER", "PRIMARY", "REFERENCES", "RIGHT", "SELECT", "SET", "TABLE",
    "THEN", "TO", "UNION", "UNIQUE", "UPDATE", "USING", "VALUES", "WHEN", "WHERE", "WITH",
];
// Listas oficiales de palabras reservadas de cada motor (MySQL 8.4 junto
// con las propias de MariaDB 11, PostgreSQL 18, SQL Server 2022 y las
// palabras clave de SQLite). Citar de más no hace daño; de menos, rompe el
// SQL generado (una tabla «rows» o «release»).
const RESERVADAS_MYSQL: &[&str] = &[
    "ACCESSIBLE", "ADD", "ALL", "ALTER", "ANALYZE", "AND", "AS", "ASC", "ASENSITIVE", "BEFORE", "BETWEEN", "BIGINT",
    "BINARY", "BLOB", "BOTH", "BY", "CALL", "CASCADE", "CASE", "CHANGE", "CHAR", "CHARACTER", "CHECK", "COLLATE",
    "COLUMN", "CONDITION", "CONSTRAINT", "CONTINUE", "CONVERT", "CREATE", "CROSS", "CUBE", "CUME_DIST",
    "CURRENT_DATE", "CURRENT_ROLE", "CURRENT_TIME", "CURRENT_TIMESTAMP", "CURRENT_USER", "CURSOR", "DATABASE",
    "DATABASES", "DAY_HOUR", "DAY_MICROSECOND", "DAY_MINUTE", "DAY_SECOND", "DEC", "DECIMAL", "DECLARE", "DEFAULT",
    "DELAYED", "DELETE", "DELETE_DOMAIN_ID", "DENSE_RANK", "DESC", "DESCRIBE", "DETERMINISTIC", "DISTINCT",
    "DISTINCTROW", "DIV", "DOUBLE", "DO_DOMAIN_IDS", "DROP", "DUAL", "EACH", "ELSE", "ELSEIF", "EMPTY", "ENCLOSED",
    "ESCAPED", "EXCEPT", "EXISTS", "EXIT", "EXPLAIN", "FALSE", "FETCH", "FIRST_VALUE", "FLOAT", "FLOAT4", "FLOAT8",
    "FOR", "FORCE", "FOREIGN", "FROM", "FULLTEXT", "FUNCTION", "GENERAL", "GENERATED", "GET", "GRANT", "GROUP",
    "GROUPING", "GROUPS", "HAVING", "HIGH_PRIORITY", "HOUR_MICROSECOND", "HOUR_MINUTE", "HOUR_SECOND", "IF",
    "IGNORE", "IGNORE_DOMAIN_IDS", "IGNORE_SERVER_IDS", "IN", "INDEX", "INFILE", "INNER", "INOUT", "INSENSITIVE",
    "INSERT", "INT", "INT1", "INT2", "INT3", "INT4", "INT8", "INTEGER", "INTERSECT", "INTERVAL", "INTO",
    "IO_AFTER_GTIDS", "IO_BEFORE_GTIDS", "IS", "ITERATE", "JOIN", "JSON_TABLE", "KEY", "KEYS", "KILL", "LAG",
    "LAST_VALUE", "LATERAL", "LEAD", "LEADING", "LEAVE", "LEFT", "LIKE", "LIMIT", "LINEAR", "LINES", "LOAD",
    "LOCALTIME", "LOCALTIMESTAMP", "LOCK", "LONG", "LONGBLOB", "LONGTEXT", "LOOP", "LOW_PRIORITY", "MASTER_BIND",
    "MASTER_HEARTBEAT_PERIOD", "MASTER_SSL_VERIFY_SERVER_CERT", "MATCH", "MAXVALUE", "MEDIUMBLOB", "MEDIUMINT",
    "MEDIUMTEXT", "MIDDLEINT", "MINUTE_MICROSECOND", "MINUTE_SECOND", "MOD", "MODIFIES", "NATURAL", "NOT",
    "NO_WRITE_TO_BINLOG", "NTH_VALUE", "NTILE", "NULL", "NUMERIC", "OF", "OFFSET", "ON", "OPTIMIZE",
    "OPTIMIZER_COSTS", "OPTION", "OPTIONALLY", "OR", "ORDER", "OUT", "OUTER", "OUTFILE", "OVER", "PAGE_CHECKSUM",
    "PARSE_VCOL_EXPR", "PARTITION", "PERCENT_RANK", "POSITION", "PRECISION", "PRIMARY", "PROCEDURE", "PURGE",
    "RANGE", "RANK", "READ", "READS", "READ_WRITE", "REAL", "RECURSIVE", "REFERENCES", "REF_SYSTEM_ID", "REGEXP",
    "RELEASE", "RENAME", "REPEAT", "REPLACE", "REQUIRE", "RESIGNAL", "RESTRICT", "RETURN", "RETURNING", "REVOKE",
    "RIGHT", "RLIKE", "ROW", "ROWNUM", "ROWS", "ROW_NUMBER", "SCHEMA", "SCHEMAS", "SECOND_MICROSECOND", "SELECT",
    "SENSITIVE", "SEPARATOR", "SET", "SHOW", "SIGNAL", "SLOW", "SMALLINT", "SPATIAL", "SPECIFIC", "SQL",
    "SQLEXCEPTION", "SQLSTATE", "SQLWARNING", "SQL_BIG_RESULT", "SQL_CALC_FOUND_ROWS", "SQL_SMALL_RESULT", "SSL",
    "STARTING", "STATS_AUTO_RECALC", "STATS_PERSISTENT", "STATS_SAMPLE_PAGES", "STORED", "STRAIGHT_JOIN", "SYSTEM",
    "TABLE", "TERMINATED", "THEN", "TINYBLOB", "TINYINT", "TINYTEXT", "TO", "TRAILING", "TRIGGER", "TRUE", "UNDO",
    "UNION", "UNIQUE", "UNLOCK", "UNSIGNED", "UPDATE", "USAGE", "USE", "USING", "UTC_DATE", "UTC_TIME",
    "UTC_TIMESTAMP", "VALUES", "VARBINARY", "VARCHAR", "VARCHARACTER", "VARYING", "VIRTUAL", "WHEN", "WHERE",
    "WHILE", "WINDOW", "WITH", "WRITE", "XOR", "YEAR_MONTH", "ZEROFILL",
];
const RESERVADAS_POSTGRES: &[&str] = &[
    "ALL", "ANALYSE", "ANALYZE", "AND", "ANY", "ARRAY", "AS", "ASC", "ASYMMETRIC", "AUTHORIZATION", "BINARY",
    "BOTH", "CASE", "CAST", "CHECK", "COLLATE", "COLLATION", "COLUMN", "CONCURRENTLY", "CONSTRAINT", "CREATE",
    "CROSS", "CURRENT_CATALOG", "CURRENT_DATE", "CURRENT_ROLE", "CURRENT_SCHEMA", "CURRENT_TIME",
    "CURRENT_TIMESTAMP", "CURRENT_USER", "DEFAULT", "DEFERRABLE", "DESC", "DISTINCT", "DO", "ELSE", "END", "EXCEPT",
    "FALSE", "FETCH", "FOR", "FOREIGN", "FREEZE", "FROM", "FULL", "GRANT", "GROUP", "HAVING", "ILIKE", "IN",
    "INITIALLY", "INNER", "INTERSECT", "INTO", "IS", "ISNULL", "JOIN", "LATERAL", "LEADING", "LEFT", "LIKE",
    "LIMIT", "LOCALTIME", "LOCALTIMESTAMP", "NATURAL", "NOT", "NOTNULL", "NULL", "OFFSET", "ON", "ONLY", "OR",
    "ORDER", "OUTER", "OVERLAPS", "PLACING", "PRIMARY", "REFERENCES", "RETURNING", "RIGHT", "SELECT",
    "SESSION_USER", "SIMILAR", "SOME", "SYMMETRIC", "SYSTEM_USER", "TABLE", "TABLESAMPLE", "THEN", "TO", "TRAILING",
    "TRUE", "UNION", "UNIQUE", "USER", "USING", "VARIADIC", "VERBOSE", "WHEN", "WHERE", "WINDOW", "WITH",
];
const RESERVADAS_SQLSERVER: &[&str] = &[
    "ADD", "ALL", "ALTER", "AND", "ANY", "AS", "ASC", "AUTHORIZATION", "BACKUP", "BEGIN", "BETWEEN", "BREAK",
    "BROWSE", "BULK", "BY", "CASCADE", "CASE", "CHECK", "CHECKPOINT", "CLOSE", "CLUSTERED", "COALESCE", "COLLATE",
    "COLUMN", "COMMIT", "COMPUTE", "CONSTRAINT", "CONTAINS", "CONTAINSTABLE", "CONTINUE", "CONVERT", "CREATE",
    "CROSS", "CURRENT", "CURRENT_DATE", "CURRENT_TIME", "CURRENT_TIMESTAMP", "CURRENT_USER", "CURSOR", "DATABASE",
    "DBCC", "DEALLOCATE", "DECLARE", "DEFAULT", "DELETE", "DENY", "DESC", "DISK", "DISTINCT", "DISTRIBUTED",
    "DOUBLE", "DROP", "DUMP", "ELSE", "END", "ERRLVL", "ESCAPE", "EXCEPT", "EXEC", "EXECUTE", "EXISTS", "EXIT",
    "EXTERNAL", "FETCH", "FILE", "FILLFACTOR", "FOR", "FOREIGN", "FREETEXT", "FREETEXTTABLE", "FROM", "FULL",
    "FUNCTION", "GOTO", "GRANT", "GROUP", "HAVING", "HOLDLOCK", "IDENTITY", "IDENTITYCOL", "IDENTITY_INSERT", "IF",
    "IN", "INDEX", "INNER", "INSERT", "INTERSECT", "INTO", "IS", "JOIN", "KEY", "KILL", "LEFT", "LIKE", "LINENO",
    "LOAD", "MERGE", "NATIONAL", "NOCHECK", "NONCLUSTERED", "NOT", "NULL", "NULLIF", "OF", "OFF", "OFFSETS", "ON",
    "OPEN", "OPENDATASOURCE", "OPENQUERY", "OPENROWSET", "OPENXML", "OPTION", "OR", "ORDER", "OUTER", "OVER",
    "PERCENT", "PIVOT", "PLAN", "PRECISION", "PRIMARY", "PRINT", "PROC", "PROCEDURE", "PUBLIC", "RAISERROR", "READ",
    "READTEXT", "RECONFIGURE", "REFERENCES", "REPLICATION", "RESTORE", "RESTRICT", "RETURN", "REVERT", "REVOKE",
    "RIGHT", "ROLLBACK", "ROWCOUNT", "ROWGUIDCOL", "RULE", "SAVE", "SCHEMA", "SECURITYAUDIT", "SELECT",
    "SEMANTICKEYPHRASETABLE", "SEMANTICSIMILARITYDETAILSTABLE", "SEMANTICSIMILARITYTABLE", "SESSION_USER", "SET",
    "SETUSER", "SHUTDOWN", "SOME", "STATISTICS", "SYSTEM_USER", "TABLE", "TABLESAMPLE", "TEXTSIZE", "THEN", "TO",
    "TOP", "TRAN", "TRANSACTION", "TRIGGER", "TRUNCATE", "TRY_CONVERT", "TSEQUAL", "UNION", "UNIQUE", "UNPIVOT",
    "UPDATE", "UPDATETEXT", "USE", "USER", "VALUES", "VARYING", "VIEW", "WAITFOR", "WHEN", "WHERE", "WHILE", "WITH",
    "WITHIN", "WRITETEXT",
];
const RESERVADAS_SQLITE: &[&str] = &[
    "ABORT", "ACTION", "ADD", "AFTER", "ALL", "ALTER", "ALWAYS", "ANALYZE", "AND", "AS", "ASC", "ATTACH",
    "AUTOINCREMENT", "BEFORE", "BEGIN", "BETWEEN", "BY", "CASCADE", "CASE", "CAST", "CHECK", "COLLATE", "COLUMN",
    "COMMIT", "CONFLICT", "CONSTRAINT", "CREATE", "CROSS", "CURRENT", "CURRENT_DATE", "CURRENT_TIME",
    "CURRENT_TIMESTAMP", "DATABASE", "DEFAULT", "DEFERRABLE", "DEFERRED", "DELETE", "DESC", "DETACH", "DISTINCT",
    "DO", "DROP", "EACH", "ELSE", "END", "ESCAPE", "EXCEPT", "EXCLUDE", "EXCLUSIVE", "EXISTS", "EXPLAIN", "FAIL",
    "FILTER", "FIRST", "FOLLOWING", "FOR", "FOREIGN", "FROM", "FULL", "GENERATED", "GLOB", "GROUP", "GROUPS",
    "HAVING", "IF", "IGNORE", "IMMEDIATE", "IN", "INDEX", "INDEXED", "INITIALLY", "INNER", "INSERT", "INSTEAD",
    "INTERSECT", "INTO", "IS", "ISNULL", "JOIN", "KEY", "LAST", "LEFT", "LIKE", "LIMIT", "MATCH", "MATERIALIZED",
    "NATURAL", "NO", "NOT", "NOTHING", "NOTNULL", "NULL", "NULLS", "OF", "OFFSET", "ON", "OR", "ORDER", "OTHERS",
    "OUTER", "OVER", "PARTITION", "PLAN", "PRAGMA", "PRECEDING", "PRIMARY", "QUERY", "RAISE", "RANGE", "RECURSIVE",
    "REFERENCES", "REGEXP", "REINDEX", "RELEASE", "RENAME", "REPLACE", "RESTRICT", "RETURNING", "RIGHT", "ROLLBACK",
    "ROW", "ROWS", "SAVEPOINT", "SELECT", "SET", "TABLE", "TEMP", "TEMPORARY", "THEN", "TIES", "TO", "TRANSACTION",
    "TRIGGER", "UNBOUNDED", "UNION", "UNIQUE", "UPDATE", "USING", "VACUUM", "VALUES", "VIEW", "VIRTUAL", "WHEN",
    "WHERE", "WINDOW", "WITH", "WITHOUT",
];

/// Palabras clave comunes que ofrece el autocompletado.
const CLAVE_COMUNES: &[&str] = &[
    "ADD", "ALL", "ALTER", "ALTER TABLE", "AND", "AS", "ASC", "AVG", "BEGIN", "BETWEEN", "BY", "CASCADE", "CASE",
    "CAST", "CHECK", "COALESCE", "COLUMN", "COMMIT", "CONSTRAINT", "COUNT", "CREATE", "CREATE INDEX", "CREATE TABLE",
    "CREATE VIEW", "CROSS JOIN", "CURRENT_DATE", "CURRENT_TIMESTAMP", "DEFAULT", "DELETE", "DELETE FROM", "DESC",
    "DISTINCT", "DROP", "DROP TABLE", "ELSE", "END", "EXCEPT", "EXISTS", "FALSE", "FOREIGN KEY", "FROM", "GROUP BY",
    "HAVING", "IN", "INDEX", "INNER JOIN", "INSERT", "INSERT INTO", "INTERSECT", "INTO", "IS", "IS NOT NULL",
    "IS NULL", "JOIN", "KEY", "LEFT JOIN", "LIKE", "MAX", "MIN", "NOT", "NOT NULL", "NULL", "ON", "OR", "ORDER BY",
    "OUTER", "OVER", "PARTITION BY", "PRIMARY KEY", "REFERENCES", "RIGHT JOIN", "ROLLBACK", "SAVEPOINT", "SELECT",
    "SET", "SUM", "TABLE", "THEN", "TRUE", "TRUNCATE TABLE", "UNION", "UNION ALL", "UNIQUE", "UPDATE", "USING",
    "VALUES", "VIEW", "WHEN", "WHERE", "WINDOW", "WITH",
];
const CLAVE_MYSQL: &[&str] = &[
    "AUTO_INCREMENT", "CHARSET", "COLLATE", "DATABASE", "DELIMITER", "DESCRIBE", "DUAL", "ENGINE", "EXPLAIN",
    "FORCE INDEX", "IGNORE", "INTERVAL", "LOCK TABLES", "ON DUPLICATE KEY UPDATE", "REGEXP", "RENAME TABLE",
    "REPLACE INTO", "SHOW", "SHOW COLUMNS", "SHOW CREATE TABLE", "SHOW DATABASES", "SHOW INDEX", "SHOW PROCESSLIST",
    "SHOW TABLES", "START TRANSACTION", "STRAIGHT_JOIN", "UNLOCK TABLES", "UNSIGNED", "USE", "WITH ROLLUP",
];
const CLAVE_MARIADB: &[&str] = &["RETURNING", "SEQUENCE", "SYSTEM VERSIONING"];
const CLAVE_POSTGRES: &[&str] = &[
    "ANALYZE", "ARRAY", "COMMENT ON", "CONFLICT", "COPY", "DISTINCT ON", "DO", "DO NOTHING", "DO UPDATE SET",
    "EXPLAIN", "EXPLAIN ANALYZE", "FETCH FIRST", "FILTER", "GENERATED", "IDENTITY", "ILIKE", "INTERVAL", "LATERAL",
    "MATERIALIZED", "NOT ILIKE", "ON CONFLICT", "RETURNING", "SCHEMA", "SEQUENCE", "SIMILAR TO", "TABLESAMPLE",
    "VACUUM",
];
const CLAVE_SQLITE: &[&str] = &[
    "ANALYZE", "ATTACH", "AUTOINCREMENT", "CONFLICT", "DETACH", "EXPLAIN", "EXPLAIN QUERY PLAN", "GLOB", "INDEXED BY",
    "INSERT OR IGNORE", "INSERT OR REPLACE", "ON CONFLICT", "PRAGMA", "REINDEX", "REPLACE INTO", "RETURNING",
    "ROWID", "STRICT", "VACUUM", "WITHOUT ROWID",
];
const CLAVE_SQLSERVER: &[&str] = &[
    "APPLY", "BEGIN TRANSACTION", "CROSS APPLY", "DECLARE", "EXEC", "EXECUTE", "FETCH NEXT", "GO", "IDENTITY",
    "MERGE", "NOLOCK", "OFFSET", "OUTER APPLY", "OUTPUT", "PIVOT", "PRINT", "PROCEDURE", "ROWS", "ROWS ONLY",
    "SET NOCOUNT ON", "TOP", "TRY_CAST", "UNPIVOT", "WITH (NOLOCK)",
];

macro_rules! f {
    ($nombre:expr, $firma:expr, $desc:expr, $fam:ident) => {
        FuncionSql { nombre: $nombre, firma: $firma, descripcion: $desc, familia: FamiliaFuncion::$fam }
    };
}

/// Funciones de casi todos los motores.
const FUNCIONES_COMUNES: &[FuncionSql] = &[
    f!("COUNT", "COUNT(expresión)", "Cuenta filas (con *) o valores no nulos de la expresión.", Agregado),
    f!("SUM", "SUM(expresión)", "Suma los valores no nulos.", Agregado),
    f!("AVG", "AVG(expresión)", "Media de los valores no nulos.", Agregado),
    f!("MIN", "MIN(expresión)", "Valor mínimo.", Agregado),
    f!("MAX", "MAX(expresión)", "Valor máximo.", Agregado),
    f!("COALESCE", "COALESCE(valor, alternativa, …)", "Devuelve el primer valor que no sea NULL.", Condicional),
    f!("NULLIF", "NULLIF(a, b)", "NULL si a y b son iguales; si no, a.", Condicional),
    f!("CAST", "CAST(expresión AS tipo)", "Convierte un valor a otro tipo.", Conversion),
    f!("ABS", "ABS(número)", "Valor absoluto.", Numerica),
    f!("ROUND", "ROUND(número, decimales)", "Redondea a los decimales indicados.", Numerica),
    f!("UPPER", "UPPER(texto)", "Pasa el texto a mayúsculas.", Texto),
    f!("LOWER", "LOWER(texto)", "Pasa el texto a minúsculas.", Texto),
    f!("TRIM", "TRIM(texto)", "Quita los espacios del principio y del final.", Texto),
    f!("LTRIM", "LTRIM(texto)", "Quita los espacios del principio.", Texto),
    f!("RTRIM", "RTRIM(texto)", "Quita los espacios del final.", Texto),
    f!("REPLACE", "REPLACE(texto, buscar, poner)", "Sustituye todas las apariciones de un texto.", Texto),
    f!("ROW_NUMBER", "ROW_NUMBER() OVER (…)", "Número de fila dentro de la ventana.", Ventana),
    f!("RANK", "RANK() OVER (…)", "Puesto con huecos tras los empates.", Ventana),
    f!("DENSE_RANK", "DENSE_RANK() OVER (…)", "Puesto sin huecos tras los empates.", Ventana),
    f!("LAG", "LAG(expresión, desplazamiento) OVER (…)", "Valor de una fila anterior de la ventana.", Ventana),
    f!("LEAD", "LEAD(expresión, desplazamiento) OVER (…)", "Valor de una fila posterior de la ventana.", Ventana),
    f!("FIRST_VALUE", "FIRST_VALUE(expresión) OVER (…)", "Primer valor de la ventana.", Ventana),
    f!("LAST_VALUE", "LAST_VALUE(expresión) OVER (…)", "Último valor de la ventana.", Ventana),
    f!("NTILE", "NTILE(n) OVER (…)", "Reparte las filas en n grupos.", Ventana),
];

const FUNCIONES_MYSQL: &[FuncionSql] = &[
    f!("GROUP_CONCAT", "GROUP_CONCAT(expresión SEPARATOR ', ')", "Une los valores del grupo en un texto.", Agregado),
    f!("JSON_ARRAYAGG", "JSON_ARRAYAGG(expresión)", "Junta los valores del grupo en un array JSON.", Agregado),
    f!("CONCAT", "CONCAT(a, b, …)", "Une textos.", Texto),
    f!("CONCAT_WS", "CONCAT_WS(separador, a, b, …)", "Une textos con un separador.", Texto),
    f!("SUBSTRING", "SUBSTRING(texto, inicio, longitud)", "Parte de un texto.", Texto),
    f!("CHAR_LENGTH", "CHAR_LENGTH(texto)", "Longitud en caracteres.", Texto),
    f!("LENGTH", "LENGTH(texto)", "Longitud en bytes.", Texto),
    f!("LOCATE", "LOCATE(buscar, texto)", "Posición de un texto dentro de otro (0 si no está).", Texto),
    f!("LPAD", "LPAD(texto, longitud, relleno)", "Rellena por la izquierda.", Texto),
    f!("NOW", "NOW()", "Fecha y hora actuales.", FechaHora),
    f!("CURDATE", "CURDATE()", "Fecha de hoy.", FechaHora),
    f!("DATE", "DATE(fecha_hora)", "Parte de fecha.", FechaHora),
    f!("DATE_ADD", "DATE_ADD(fecha, INTERVAL n DAY)", "Suma un intervalo a una fecha.", FechaHora),
    f!("DATE_SUB", "DATE_SUB(fecha, INTERVAL n DAY)", "Resta un intervalo a una fecha.", FechaHora),
    f!("DATEDIFF", "DATEDIFF(fin, inicio)", "Días entre dos fechas.", FechaHora),
    f!("DATE_FORMAT", "DATE_FORMAT(fecha, '%Y-%m-%d')", "Da formato a una fecha.", FechaHora),
    f!("YEAR", "YEAR(fecha)", "Año de una fecha.", FechaHora),
    f!("MONTH", "MONTH(fecha)", "Mes de una fecha.", FechaHora),
    f!("DAY", "DAY(fecha)", "Día del mes.", FechaHora),
    f!("TIMESTAMPDIFF", "TIMESTAMPDIFF(unidad, inicio, fin)", "Diferencia entre dos fechas en la unidad indicada.", FechaHora),
    f!("IF", "IF(condición, si, si_no)", "Elige un valor según la condición.", Condicional),
    f!("IFNULL", "IFNULL(valor, alternativa)", "La alternativa si el valor es NULL.", Condicional),
    f!("CONVERT", "CONVERT(expresión, tipo)", "Convierte un valor a otro tipo.", Conversion),
    f!("JSON_EXTRACT", "JSON_EXTRACT(json, '$.ruta')", "Extrae un valor de un JSON.", Json),
    f!("JSON_UNQUOTE", "JSON_UNQUOTE(json)", "Quita las comillas a un valor JSON.", Json),
    f!("JSON_OBJECT", "JSON_OBJECT(clave, valor, …)", "Crea un objeto JSON.", Json),
    f!("CEIL", "CEIL(número)", "Redondea hacia arriba.", Numerica),
    f!("FLOOR", "FLOOR(número)", "Redondea hacia abajo.", Numerica),
    f!("MOD", "MOD(a, b)", "Resto de la división.", Numerica),
    f!("RAND", "RAND()", "Número aleatorio entre 0 y 1.", Numerica),
    f!("DATABASE", "DATABASE()", "Base de datos actual.", Sistema),
    f!("LAST_INSERT_ID", "LAST_INSERT_ID()", "Último valor AUTO_INCREMENT generado.", Sistema),
    f!("VERSION", "VERSION()", "Versión del servidor.", Sistema),
];

const FUNCIONES_MARIADB: &[FuncionSql] = &[
    f!("JSON_VALUE", "JSON_VALUE(json, '$.ruta')", "Valor escalar de un JSON.", Json),
    f!("NEXTVAL", "NEXTVAL(secuencia)", "Siguiente valor de una secuencia.", Sistema),
];

const FUNCIONES_POSTGRES: &[FuncionSql] = &[
    f!("STRING_AGG", "STRING_AGG(expresión, ', ')", "Une los valores del grupo en un texto.", Agregado),
    f!("ARRAY_AGG", "ARRAY_AGG(expresión)", "Junta los valores del grupo en un array.", Agregado),
    f!("JSON_AGG", "JSON_AGG(expresión)", "Junta los valores del grupo en un array JSON.", Agregado),
    f!("JSONB_AGG", "JSONB_AGG(expresión)", "Junta los valores del grupo en un array JSONB.", Agregado),
    f!("BOOL_AND", "BOOL_AND(condición)", "Verdadero si todas lo son.", Agregado),
    f!("BOOL_OR", "BOOL_OR(condición)", "Verdadero si alguna lo es.", Agregado),
    f!("CONCAT", "CONCAT(a, b, …)", "Une textos (ignora los NULL).", Texto),
    f!("SUBSTRING", "SUBSTRING(texto FROM inicio FOR longitud)", "Parte de un texto.", Texto),
    f!("LENGTH", "LENGTH(texto)", "Longitud en caracteres.", Texto),
    f!("POSITION", "POSITION(buscar IN texto)", "Posición de un texto dentro de otro.", Texto),
    f!("SPLIT_PART", "SPLIT_PART(texto, separador, n)", "Trozo n de un texto partido por el separador.", Texto),
    f!("REGEXP_REPLACE", "REGEXP_REPLACE(texto, patrón, poner)", "Sustituye con expresiones regulares.", Texto),
    f!("LPAD", "LPAD(texto, longitud, relleno)", "Rellena por la izquierda.", Texto),
    f!("INITCAP", "INITCAP(texto)", "Pone en mayúscula la primera letra de cada palabra.", Texto),
    f!("NOW", "NOW()", "Fecha y hora actuales (con zona).", FechaHora),
    f!("DATE_TRUNC", "DATE_TRUNC('month', fecha)", "Trunca una fecha a la unidad indicada.", FechaHora),
    f!("DATE_PART", "DATE_PART('year', fecha)", "Parte de una fecha.", FechaHora),
    f!("EXTRACT", "EXTRACT(YEAR FROM fecha)", "Parte de una fecha.", FechaHora),
    f!("AGE", "AGE(fin, inicio)", "Intervalo entre dos fechas.", FechaHora),
    f!("TO_CHAR", "TO_CHAR(valor, 'YYYY-MM-DD')", "Da formato a una fecha o número.", Conversion),
    f!("TO_DATE", "TO_DATE(texto, 'YYYY-MM-DD')", "Convierte un texto en fecha.", Conversion),
    f!("TO_NUMBER", "TO_NUMBER(texto, formato)", "Convierte un texto en número.", Conversion),
    f!("GREATEST", "GREATEST(a, b, …)", "El mayor de los valores.", Condicional),
    f!("LEAST", "LEAST(a, b, …)", "El menor de los valores.", Condicional),
    f!("JSONB_EXTRACT_PATH_TEXT", "JSONB_EXTRACT_PATH_TEXT(json, 'clave', …)", "Texto de una ruta de un JSONB.", Json),
    f!("JSONB_BUILD_OBJECT", "JSONB_BUILD_OBJECT(clave, valor, …)", "Crea un objeto JSONB.", Json),
    f!("TO_JSONB", "TO_JSONB(valor)", "Convierte un valor a JSONB.", Json),
    f!("CEIL", "CEIL(número)", "Redondea hacia arriba.", Numerica),
    f!("FLOOR", "FLOOR(número)", "Redondea hacia abajo.", Numerica),
    f!("MOD", "MOD(a, b)", "Resto de la división.", Numerica),
    f!("RANDOM", "RANDOM()", "Número aleatorio entre 0 y 1.", Numerica),
    f!("GENERATE_SERIES", "GENERATE_SERIES(inicio, fin, paso)", "Genera una serie de valores (en FROM).", Sistema),
    f!("CURRENT_USER", "CURRENT_USER", "Usuario actual.", Sistema),
    f!("VERSION", "VERSION()", "Versión del servidor.", Sistema),
    f!("GEN_RANDOM_UUID", "GEN_RANDOM_UUID()", "UUID aleatorio.", Sistema),
];

const FUNCIONES_SQLITE: &[FuncionSql] = &[
    f!("GROUP_CONCAT", "GROUP_CONCAT(expresión, ', ')", "Une los valores del grupo en un texto.", Agregado),
    f!("TOTAL", "TOTAL(expresión)", "Suma como número real (0 si no hay filas).", Agregado),
    f!("SUBSTR", "SUBSTR(texto, inicio, longitud)", "Parte de un texto.", Texto),
    f!("LENGTH", "LENGTH(texto)", "Longitud en caracteres.", Texto),
    f!("INSTR", "INSTR(texto, buscar)", "Posición de un texto dentro de otro (0 si no está).", Texto),
    f!("PRINTF", "PRINTF('%s', valor, …)", "Da formato a un texto.", Texto),
    f!("DATE", "DATE('now')", "Fecha (texto AAAA-MM-DD) con modificadores.", FechaHora),
    f!("DATETIME", "DATETIME('now')", "Fecha y hora (texto) con modificadores.", FechaHora),
    f!("TIME", "TIME('now')", "Hora (texto) con modificadores.", FechaHora),
    f!("STRFTIME", "STRFTIME('%Y-%m', fecha)", "Da formato a una fecha.", FechaHora),
    f!("JULIANDAY", "JULIANDAY(fecha)", "Día juliano (para restar fechas).", FechaHora),
    f!("UNIXEPOCH", "UNIXEPOCH(fecha)", "Segundos desde 1970.", FechaHora),
    f!("IFNULL", "IFNULL(valor, alternativa)", "La alternativa si el valor es NULL.", Condicional),
    f!("IIF", "IIF(condición, si, si_no)", "Elige un valor según la condición.", Condicional),
    f!("TYPEOF", "TYPEOF(valor)", "Tipo del valor guardado.", Conversion),
    f!("JSON_EXTRACT", "JSON_EXTRACT(json, '$.ruta')", "Extrae un valor de un JSON.", Json),
    f!("JSON_OBJECT", "JSON_OBJECT(clave, valor, …)", "Crea un objeto JSON.", Json),
    f!("JSON_GROUP_ARRAY", "JSON_GROUP_ARRAY(expresión)", "Junta los valores del grupo en un array JSON.", Agregado),
    f!("RANDOM", "RANDOM()", "Entero aleatorio.", Numerica),
    f!("LAST_INSERT_ROWID", "LAST_INSERT_ROWID()", "ROWID de la última fila insertada.", Sistema),
    f!("CHANGES", "CHANGES()", "Filas cambiadas por la última sentencia.", Sistema),
    f!("SQLITE_VERSION", "SQLITE_VERSION()", "Versión de SQLite.", Sistema),
];

const FUNCIONES_SQLSERVER: &[FuncionSql] = &[
    f!("COUNT_BIG", "COUNT_BIG(expresión)", "Como COUNT pero devuelve bigint.", Agregado),
    f!("STRING_AGG", "STRING_AGG(expresión, ', ')", "Une los valores del grupo en un texto.", Agregado),
    f!("STDEV", "STDEV(expresión)", "Desviación típica.", Agregado),
    f!("CONCAT", "CONCAT(a, b, …)", "Une textos (ignora los NULL).", Texto),
    f!("SUBSTRING", "SUBSTRING(texto, inicio, longitud)", "Parte de un texto.", Texto),
    f!("LEN", "LEN(texto)", "Longitud en caracteres (sin espacios finales).", Texto),
    f!("CHARINDEX", "CHARINDEX(buscar, texto)", "Posición de un texto dentro de otro (0 si no está).", Texto),
    f!("LEFT", "LEFT(texto, n)", "Primeros n caracteres.", Texto),
    f!("RIGHT", "RIGHT(texto, n)", "Últimos n caracteres.", Texto),
    f!("FORMAT", "FORMAT(valor, 'yyyy-MM-dd')", "Da formato a una fecha o número.", Texto),
    f!("GETDATE", "GETDATE()", "Fecha y hora actuales.", FechaHora),
    f!("SYSDATETIME", "SYSDATETIME()", "Fecha y hora actuales (datetime2).", FechaHora),
    f!("DATEADD", "DATEADD(day, n, fecha)", "Suma un intervalo a una fecha.", FechaHora),
    f!("DATEDIFF", "DATEDIFF(day, inicio, fin)", "Diferencia entre dos fechas en la unidad indicada.", FechaHora),
    f!("DATEPART", "DATEPART(year, fecha)", "Parte de una fecha.", FechaHora),
    f!("DATEFROMPARTS", "DATEFROMPARTS(año, mes, día)", "Construye una fecha.", FechaHora),
    f!("EOMONTH", "EOMONTH(fecha)", "Último día del mes.", FechaHora),
    f!("YEAR", "YEAR(fecha)", "Año de una fecha.", FechaHora),
    f!("MONTH", "MONTH(fecha)", "Mes de una fecha.", FechaHora),
    f!("DAY", "DAY(fecha)", "Día del mes.", FechaHora),
    f!("ISNULL", "ISNULL(valor, alternativa)", "La alternativa si el valor es NULL.", Condicional),
    f!("IIF", "IIF(condición, si, si_no)", "Elige un valor según la condición.", Condicional),
    f!("CONVERT", "CONVERT(tipo, expresión, estilo)", "Convierte un valor a otro tipo.", Conversion),
    f!("TRY_CAST", "TRY_CAST(expresión AS tipo)", "Convierte o devuelve NULL si no se puede.", Conversion),
    f!("TRY_CONVERT", "TRY_CONVERT(tipo, expresión)", "Convierte o devuelve NULL si no se puede.", Conversion),
    f!("JSON_VALUE", "JSON_VALUE(json, '$.ruta')", "Valor escalar de un JSON.", Json),
    f!("JSON_QUERY", "JSON_QUERY(json, '$.ruta')", "Objeto o array de un JSON.", Json),
    f!("OPENJSON", "OPENJSON(json)", "Convierte un JSON en filas (en FROM).", Json),
    f!("CEILING", "CEILING(número)", "Redondea hacia arriba.", Numerica),
    f!("FLOOR", "FLOOR(número)", "Redondea hacia abajo.", Numerica),
    f!("NEWID", "NEWID()", "Identificador único aleatorio.", Sistema),
    f!("SCOPE_IDENTITY", "SCOPE_IDENTITY()", "Último IDENTITY generado en este ámbito.", Sistema),
    f!("DB_NAME", "DB_NAME()", "Base de datos actual.", Sistema),
    f!("OBJECT_ID", "OBJECT_ID('esquema.objeto')", "Identificador de un objeto.", Sistema),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservadas_de_cada_motor() {
        for t in ["rows", "release", "lock", "div", "condition", "rank", "match", "mod", "signal", "usage"] {
            assert_eq!(Dialecto::MariaDb.citar_si_hace_falta(t), format!("`{t}`"), "{t}");
            assert_eq!(Dialecto::MySql.citar_si_hace_falta(t), format!("`{t}`"), "{t}");
        }
        for t in ["percent", "plan", "open", "rule", "fetch", "browse"] {
            assert_eq!(Dialecto::SqlServer.citar_si_hace_falta(t), format!("[{t}]"), "{t}");
        }
        assert_eq!(Dialecto::Postgres.citar_si_hace_falta("verbose"), "\"verbose\"");
        assert_eq!(Dialecto::Sqlite.citar_si_hace_falta("pragma"), "\"pragma\"");
        assert_eq!(Dialecto::MariaDb.citar_si_hace_falta("clientes"), "clientes");
    }

    #[test]
    fn calificado_con_la_base_del_objeto() {
        use crate::RefTabla;
        // El caso de la conexión con master por defecto y una tabla de CONTABILIDAD.
        let t = RefTabla::en_base(Some("CONTABILIDAD"), Some("dbo"), "Cola_Envios");
        assert_eq!(t.sql(Dialecto::SqlServer), "CONTABILIDAD.dbo.Cola_Envios");
        assert_eq!(t.sin_base().sql(Dialecto::SqlServer), "dbo.Cola_Envios");
        assert_eq!(t.completo(), "CONTABILIDAD.dbo.Cola_Envios");
        // Cada parte se cita por separado: puntos, corchetes, espacios y
        // palabras reservadas dentro de un nombre.
        let d = Dialecto::SqlServer;
        assert_eq!(d.calificado_en_base(Some("CONT.2018"), Some("dbo"), "Cola.Env"), "[CONT.2018].dbo.[Cola.Env]");
        assert_eq!(d.calificado_en_base(Some("a]b"), Some("Ventas 2024"), "plan"), "[a]]b].[Ventas 2024].[plan]");
        assert_eq!(d.calificado_en_base(Some("CRONUS"), Some("dbo"), "CRONUS S.A.$Item"), "CRONUS.dbo.[CRONUS S.A.$Item]");
        assert_eq!(d.calificado_en_base(Some("CONTABILIDAD"), None, "X"), "CONTABILIDAD..X");
        assert_eq!(d.calificado_en_base(None, Some("dbo"), "X"), "dbo.X");
        // En los demás motores la base no se escribe.
        assert_eq!(t.sql(Dialecto::MariaDb), "dbo.Cola_Envios");
        assert_eq!(RefTabla::en_base(Some("otra"), Some("ventas"), "pedidos").sql(Dialecto::Postgres), "ventas.pedidos");
        assert_eq!(RefTabla::new(Some("otra"), "clientes").sql(Dialecto::MySql), "otra.clientes");
        assert_eq!(RefTabla::new(Some("aux"), "t").sql(Dialecto::Sqlite), "aux.t");
        assert_eq!(Dialecto::MySql.calificado_en_base(Some("x"), Some("mi.base"), "mi.tabla"), "`mi.base`.`mi.tabla`");
    }

    #[test]
    fn citado_por_dialecto() {
        assert_eq!(Dialecto::MySql.citar("a`b"), "`a``b`");
        assert_eq!(Dialecto::Postgres.citar("Pedidos"), "\"Pedidos\"");
        assert_eq!(Dialecto::SqlServer.citar("a]b"), "[a]]b]");
    }

    #[test]
    fn citado_solo_si_hace_falta() {
        assert_eq!(Dialecto::Postgres.citar_si_hace_falta("clientes"), "clientes");
        assert_eq!(Dialecto::Postgres.citar_si_hace_falta("Clientes"), "\"Clientes\"");
        assert_eq!(Dialecto::MySql.citar_si_hace_falta("order"), "`order`");
        assert_eq!(Dialecto::Sqlite.citar_si_hace_falta("año"), "\"año\"");
        assert_eq!(Dialecto::SqlServer.calificado(Some("dbo"), "Ventas 2026"), "dbo.[Ventas 2026]");
    }

    #[test]
    fn palabras_y_funciones() {
        for d in Dialecto::TODOS {
            let p = d.palabras_clave();
            assert!(p.contains(&"SELECT") && p.contains(&"GROUP BY"));
            assert!(p.windows(2).all(|w| w[0] < w[1]), "ordenadas y sin repetir");
            let f = d.funciones();
            assert!(f.iter().any(|x| x.nombre == "COUNT" && x.familia == FamiliaFuncion::Agregado));
            assert!(d.funcion("count").is_some());
        }
        assert!(Dialecto::SqlServer.palabras_clave().contains(&"TOP"));
        assert!(!Dialecto::SqlServer.palabras_clave().contains(&"LIMIT"));
        assert!(Dialecto::Postgres.palabras_clave().contains(&"ILIKE"));
        assert!(Dialecto::Sqlite.palabras_clave().contains(&"PRAGMA"));
        assert!(Dialecto::MariaDb.palabras_clave().contains(&"RETURNING"));
        assert!(!Dialecto::MySql.palabras_clave().contains(&"FULL JOIN"));
        assert!(Dialecto::MariaDb.funcion("GROUP_CONCAT").is_some());
        assert!(Dialecto::SqlServer.funcion("GETDATE").is_some());
        assert!(Dialecto::Postgres.funcion("GETDATE").is_none());
        assert_eq!(Dialecto::SqlServer.literal_booleano(true), "1");
        assert_eq!(Dialecto::Postgres.literal_booleano(false), "FALSE");
        assert_eq!(Dialecto::MySql.concatenar(&["'%'", "x"]), "CONCAT('%', x)");
        assert_eq!(Dialecto::SqlServer.concatenar(&["'%'", "x"]), "'%' + x");
    }

    #[test]
    fn literales_y_parametros() {
        assert_eq!(Dialecto::Postgres.literal_texto("O'Brien"), "'O''Brien'");
        assert_eq!(Dialecto::MySql.literal_texto("a\\b"), "'a\\\\b'");
        assert_eq!(Dialecto::SqlServer.literal_texto("añil"), "N'añil'");
        assert_eq!(Dialecto::Postgres.parametro(2), "$2");
        assert_eq!(Dialecto::SqlServer.parametro(1), "@P1");
    }
}
