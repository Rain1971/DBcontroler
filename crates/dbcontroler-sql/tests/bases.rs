//! Objetos de otra base o de otro esquema: el SQL generado lleva la base
//! (SQL Server) y la validación, el autocompletado, la explicación y el
//! constructor no confunden una tabla con otra del mismo nombre de la base
//! activa.

use dbcontroler_sql::completado::{OpcionesCompletado, completar, tablas_de_la_consulta};
use dbcontroler_sql::ddl::{self, DefColumna, DefinicionTabla, TipoColumna};
use dbcontroler_sql::validacion::{CodigoDiagnostico, OpcionesValidacion, Severidad, validar};
use dbcontroler_sql::{Catalogo, ColumnaCat, Dialecto, RefTabla, TablaCat, TipoTablaCat, constructor, explicacion};

fn col(nombre: &str, pk: bool) -> ColumnaCat {
    ColumnaCat { nombre: nombre.into(), tipo: "int".into(), nulable: !pk, en_clave_primaria: pk, comentario: None }
}

fn tabla(esquema: &str, nombre: &str, columnas: &[&str]) -> TablaCat {
    TablaCat {
        tabla: RefTabla::new(Some(esquema), nombre),
        tipo: TipoTablaCat::Tabla,
        columnas: columnas.iter().enumerate().map(|(i, c)| col(c, i == 0)).collect(),
        foraneas: vec![],
        filas_aprox: Some(10),
        comentario: None,
    }
}

/// Catálogo de `master` en SQL Server con una copia antigua de la tabla de
/// CONTABILIDAD (`id`, `viejo`; la de CONTABILIDAD tiene `nuevo`).
fn master() -> Catalogo {
    Catalogo {
        dialecto: Dialecto::SqlServer,
        base: Some("master".into()),
        esquema_por_defecto: Some("dbo".into()),
        ruta_busqueda: vec!["dbo".into()],
        esquemas: vec!["dbo".into()],
        tablas: vec![tabla("dbo", "Cola_Envios", &["id", "viejo"])],
        rutinas: vec![],
    }
}

fn errores(cat: &Catalogo, sql: &str) -> Vec<String> {
    validar(cat, sql, &OpcionesValidacion::default())
        .into_iter()
        .filter(|d| matches!(d.codigo, CodigoDiagnostico::ColumnaInexistente | CodigoDiagnostico::TablaInexistente))
        .map(|d| d.mensaje)
        .collect()
}

#[test]
fn sql_de_un_objeto_de_otra_base() {
    // Base activa master, objeto CONTABILIDAD.dbo.Cola_Envios: el
    // SELECT que se genera desde el navegador lleva la base.
    let t = RefTabla::en_base(Some("CONTABILIDAD"), Some("dbo"), "Cola_Envios");
    assert_eq!(format!("SELECT *\nFROM {}", t.sql(Dialecto::SqlServer)), "SELECT *\nFROM CONTABILIDAD.dbo.Cola_Envios");
    assert_eq!(ddl::borrar_tabla(Dialecto::SqlServer, &t, false).sentencias, vec!["DROP TABLE CONTABILIDAD.dbo.Cola_Envios"]);
    // Los demás motores: base.tabla en MySQL (la base es el esquema),
    // esquema.tabla en PostgreSQL y esquema_adjunto.tabla en SQLite.
    assert_eq!(RefTabla::new(Some("otra"), "clientes").sql(Dialecto::MariaDb), "otra.clientes");
    assert_eq!(RefTabla::en_base(Some("tienda"), Some("ventas"), "pedidos").sql(Dialecto::Postgres), "ventas.pedidos");
    assert_eq!(RefTabla::new(Some("aux"), "pedidos").sql(Dialecto::Sqlite), "aux.pedidos");
}

#[test]
fn validacion_con_tres_partes_de_otra_base() {
    let cat = master();
    // La columna existe en CONTABILIDAD, no en la copia de master: no se avisa.
    for sql in [
        "SELECT nuevo FROM CONTABILIDAD.dbo.Cola_Envios",
        "SELECT nuevo FROM [CONTABILIDAD].[dbo].[Cola_Envios]",
        "UPDATE CONTABILIDAD.dbo.Cola_Envios SET nuevo = 1 WHERE id = 1",
        "SELECT c.nuevo FROM CONTABILIDAD.dbo.Cola_Envios c",
    ] {
        assert!(errores(&cat, sql).is_empty(), "{sql}: {:?}", errores(&cat, sql));
    }
    // En la base del catálogo sí se comprueba, con tres partes o sin ellas.
    assert_eq!(errores(&cat, "SELECT nuevo FROM master.dbo.Cola_Envios").len(), 1);
    assert_eq!(errores(&cat, "SELECT nuevo FROM dbo.Cola_Envios").len(), 1);
    // La explicación no repite el aviso con la tabla de master.
    let e = explicacion::explicar(Dialecto::SqlServer, "SELECT nuevo FROM CONTABILIDAD.dbo.Cola_Envios", Some(&cat)).unwrap();
    assert!(e.iter().all(|x| x.advertencias.iter().all(|a| !a.contains("nuevo"))), "{e:?}");
    // Un nombre con punto dentro, citado, no se parte.
    assert!(errores(&cat, "SELECT x FROM [CONT.2018].dbo.[Cola.Env]").is_empty());
}

#[test]
fn autocompletado_con_tres_partes_de_otra_base() {
    let cat = master();
    let op = OpcionesCompletado::default();
    // Columnas: las de la tabla de CONTABILIDAD no se conocen; no se proponen las de master.
    let sql = "SELECT c. FROM CONTABILIDAD.dbo.Cola_Envios c";
    let r = completar(&cat, sql, "SELECT c.".len(), &op);
    assert!(!r.sugerencias.iter().any(|s| s.etiqueta == "viejo"), "{:?}", r.sugerencias);
    // Tablas tras «CONTABILIDAD.dbo.»: las de master no son de CONTABILIDAD.
    let sql = "SELECT * FROM CONTABILIDAD.dbo.";
    let r = completar(&cat, sql, sql.len(), &op);
    assert!(!r.sugerencias.iter().any(|s| s.etiqueta.contains("Cola_Envios")), "{:?}", r.sugerencias);
    // Con la base del catálogo, sí.
    let sql = "SELECT * FROM master.dbo.";
    let r = completar(&cat, sql, sql.len(), &op);
    assert!(r.sugerencias.iter().any(|s| s.etiqueta.contains("Cola_Envios")), "{:?}", r.sugerencias);
    // Las tablas de la consulta conservan la base.
    let t = tablas_de_la_consulta(&cat, "SELECT * FROM CONTABILIDAD.dbo.Cola_Envios", 10);
    assert_eq!(t[0].tabla, RefTabla::en_base(Some("CONTABILIDAD"), Some("dbo"), "Cola_Envios"));
}

#[test]
fn homonimas_en_varios_esquemas_se_califican() {
    // PostgreSQL: pedidos en public y en ventas. Sin calificar, el servidor
    // elegiría según el search_path, que cambia con SET search_path.
    let mut cat = master();
    cat.dialecto = Dialecto::Postgres;
    cat.base = Some("tienda".into());
    cat.esquema_por_defecto = Some("public".into());
    cat.ruta_busqueda = vec!["public".into()];
    cat.esquemas = vec!["public".into(), "ventas".into()];
    cat.tablas = vec![tabla("public", "pedidos", &["id", "total"]), tabla("ventas", "pedidos", &["id", "importe"]), tabla("public", "clientes", &["id"])];
    let op = OpcionesCompletado { alias_automaticos: false, ..OpcionesCompletado::default() };
    let sql = "SELECT * FROM ped";
    let r = completar(&cat, sql, sql.len(), &op);
    let ins: Vec<&str> = r.sugerencias.iter().filter(|s| s.etiqueta.contains("pedidos")).map(|s| s.insertar.as_str()).collect();
    assert!(ins.contains(&"public.pedidos") && ins.contains(&"ventas.pedidos"), "{ins:?}");
    let sql = "SELECT * FROM cli";
    let r = completar(&cat, sql, sql.len(), &op);
    assert!(r.sugerencias.iter().any(|s| s.insertar == "clientes"), "{:?}", r.sugerencias);
}

#[test]
fn tabla_fuera_de_la_ruta_de_busqueda() {
    // PostgreSQL con la tabla solo en ventas: sin calificar no la encuentra.
    let mut cat = master();
    cat.dialecto = Dialecto::Postgres;
    cat.base = Some("tienda".into());
    cat.esquema_por_defecto = Some("public".into());
    cat.ruta_busqueda = vec!["public".into()];
    cat.esquemas = vec!["public".into(), "ventas".into()];
    cat.tablas = vec![tabla("ventas", "pedidos", &["id", "total"])];
    let d = validar(&cat, "SELECT total FROM pedidos", &OpcionesValidacion::default());
    let aviso = d.iter().find(|x| x.codigo == CodigoDiagnostico::TablaInexistente).expect("aviso");
    assert_eq!(aviso.severidad, Severidad::Aviso);
    assert_eq!(aviso.arreglos[0].reemplazo, "ventas.pedidos");
    assert!(validar(&cat, "SELECT total FROM ventas.pedidos", &OpcionesValidacion::default()).iter().all(|x| x.codigo != CodigoDiagnostico::TablaInexistente));
    // Con el esquema en la ruta, nada.
    cat.ruta_busqueda = vec!["ventas".into(), "public".into()];
    assert!(validar(&cat, "SELECT total FROM pedidos", &OpcionesValidacion::default()).iter().all(|x| x.codigo != CodigoDiagnostico::TablaInexistente));
}

#[test]
fn constructor_con_la_base_del_catalogo() {
    let cat = master();
    assert!(constructor::desde_sql(Dialecto::SqlServer, "SELECT * FROM master.dbo.Cola_Envios", Some(&cat)).is_ok());
    assert!(constructor::desde_sql(Dialecto::SqlServer, "SELECT * FROM CONTABILIDAD.dbo.Cola_Envios", Some(&cat)).is_err());
}

fn columna(n: &str) -> DefColumna {
    DefColumna {
        nombre: n.into(),
        tipo: TipoColumna::Entero32,
        nulable: true,
        defecto: None,
        autoincremento: false,
        comentario: None,
        generada: None,
        intercalacion: None,
        nombre_original: Some(n.into()),
    }
}

fn definicion(base: Option<&str>, nombre: &str) -> DefinicionTabla {
    DefinicionTabla {
        tabla: RefTabla::en_base(base, Some("dbo"), nombre),
        columnas: vec![columna("id"), columna("estado")],
        clave_primaria: vec!["id".into()],
        nombre_clave_primaria: None,
        unicas: vec![],
        comprobaciones: vec![],
        foraneas: vec![],
        indices: vec![],
        comentario: None,
        opciones: vec![],
    }
}

#[test]
fn disenador_de_sql_server_en_otra_base() {
    let d = Dialecto::SqlServer;
    let antes = definicion(Some("CONTABILIDAD"), "CRONUS S.A.$Item");
    // Renombrar una columna, cambiar el DEFAULT de otra y comentar.
    let mut despues = antes.clone();
    despues.columnas[1].nombre = "situacion".into();
    despues.columnas[0].defecto = Some("0".into());
    despues.columnas[0].comentario = Some("Clave".into());
    let s = ddl::alterar_tabla(d, &antes, &despues).unwrap().sentencias;
    // sp_rename y las propiedades extendidas, en el contexto de CONTABILIDAD y
    // con el nombre de dos partes que aceptan.
    assert!(s.contains(&"EXEC CONTABILIDAD.sys.sp_rename 'dbo.[CRONUS S.A.$Item].estado', 'situacion', 'COLUMN'".to_string()), "{s:#?}");
    assert!(s.iter().any(|x| x.starts_with("EXEC CONTABILIDAD.sys.sp_addextendedproperty")), "{s:#?}");
    // La restricción DEFAULT se busca en CONTABILIDAD con el nombre citado
    // parte por parte (con un punto dentro del nombre).
    let def = s.iter().find(|x| x.contains("default_constraints")).expect("DEFAULT");
    assert!(def.contains("FROM CONTABILIDAD.sys.default_constraints dc JOIN CONTABILIDAD.sys.columns col"), "{def}");
    assert!(def.contains("OBJECT_ID('[CONTABILIDAD].[dbo].[CRONUS S.A.$Item]')"), "{def}");
    assert!(s.contains(&"ALTER TABLE CONTABILIDAD.dbo.[CRONUS S.A.$Item] ADD DEFAULT 0 FOR id".to_string()), "{s:#?}");
    // Renombrar la tabla.
    let mut nueva = antes.clone();
    nueva.tabla.nombre = "Articulos".into();
    let s = ddl::alterar_tabla(d, &antes, &nueva).unwrap().sentencias;
    assert_eq!(s, vec!["EXEC CONTABILIDAD.sys.sp_rename 'dbo.[CRONUS S.A.$Item]', 'Articulos'"]);
    // Tabla nueva en otra base.
    let s = ddl::crear_tabla(d, &definicion(Some("CONTABILIDAD"), "tabla_nueva")).unwrap().sentencias;
    assert!(s[0].starts_with("CREATE TABLE CONTABILIDAD.dbo.tabla_nueva ("), "{s:#?}");
    // Sin base, como antes.
    let s = ddl::alterar_tabla(d, &definicion(None, "X"), &{
        let mut x = definicion(None, "X");
        x.columnas[1].nombre = "y".into();
        x
    })
    .unwrap()
    .sentencias;
    assert_eq!(s, vec!["EXEC sp_rename 'dbo.X.estado', 'y', 'COLUMN'"]);
}
