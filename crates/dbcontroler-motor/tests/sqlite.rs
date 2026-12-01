//! Pruebas completas del controlador de SQLite y de la fachada sobre una
//! base de ejemplo de una biblioteca (archivo temporal).

use std::sync::Arc;
use std::time::Duration;

use dbcontroler_motor::controlador::{DestinoConexion, Sesion};
use dbcontroler_motor::edicion::{CambioFila, LoteCambios};
use dbcontroler_motor::ejecucion::{AlFallar, Control, Cupo, EventoEjecucion, Peticion, ResumenEjecucion};
use dbcontroler_motor::fachada::{ConfigServicio, EventoServicio, OrigenExportacion, Pregunta, Servicio};
use dbcontroler_motor::historial::FiltroHistorial;
use dbcontroler_motor::introspeccion::{Ambito, RefObjeto, TipoObjeto, TipoRestriccion};
use dbcontroler_motor::perfil::{Autenticacion, Entorno, PerfilConexion};
use dbcontroler_motor::plan::ClaseOperacion;
use dbcontroler_motor::rutas::Rutas;
use dbcontroler_motor::secretos::{ClaveSecreto, Llavero, LlaveroMemoria, Secreto, SecretosPerfil, TipoSecreto};
use dbcontroler_motor::transferencia::{AlFallarFila, Formato, OpcionesCsv, OpcionesExportacion, OpcionesImportacion, PlanImportacion};
use dbcontroler_motor::volcado::{OpcionesRestauracion, OpcionesVolcado};
use dbcontroler_motor::{Dialecto, Error, Motor, TipoLogico, Valor, motores};
use dbcontroler_sql::RefTabla;

const BIBLIOTECA: &str = r#"
CREATE TABLE autores (
    id INTEGER PRIMARY KEY,
    nombre TEXT NOT NULL,
    pais TEXT
);
CREATE TABLE libros (
    id INTEGER PRIMARY KEY,
    titulo VARCHAR(200) NOT NULL,
    autor_id INTEGER REFERENCES autores(id) ON DELETE CASCADE,
    isbn TEXT UNIQUE,
    precio DECIMAL(8,2) CHECK (precio >= 0),
    publicado DATE,
    disponible BOOLEAN DEFAULT 1,
    portada BLOB,
    ficha JSON,
    codigo UUID,
    paginas_x2 INTEGER GENERATED ALWAYS AS (paginas * 2) VIRTUAL,
    paginas INTEGER
);
CREATE INDEX libros_por_autor ON libros(autor_id, titulo DESC);
CREATE VIEW libros_disponibles AS SELECT id, titulo FROM libros WHERE disponible;
CREATE TABLE socios (dni TEXT NOT NULL, nombre TEXT, CONSTRAINT dni_unico UNIQUE (dni));
CREATE TRIGGER libros_sin_precio BEFORE INSERT ON libros WHEN NEW.precio IS NULL BEGIN SELECT RAISE(ABORT, 'sin precio'); END;
INSERT INTO autores VALUES (1, 'Miguel de Cervantes', 'España'), (2, 'Emilia Pardo Bazán', 'España'), (3, 'Jorge Luis Borges', 'Argentina');
INSERT INTO libros (id, titulo, autor_id, isbn, precio, publicado, disponible, portada, ficha, codigo, paginas) VALUES
 (1, 'Don Quijote de la Mancha', 1, '978-84-0001', 19.95, '1605-01-16', 1, X'CAFE', '{"tapa": "dura"}', '6b1d2c3e-1111-4a2b-8c3d-000000000001', 1376),
 (2, 'Los pazos de Ulloa', 2, '978-84-0002', 12.50, '1886-01-01', 0, NULL, NULL, NULL, 400),
 (3, 'Ficciones', 3, '978-84-0003', 9.00, '1944-01-01', 1, NULL, '[1,2]', NULL, 200);
INSERT INTO socios VALUES ('12345678Z', 'Lucía');
"#;

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

fn perfil(archivo: &std::path::Path) -> PerfilConexion {
    let mut p = PerfilConexion::nuevo("Biblioteca", Motor::Sqlite);
    p.archivo = Some(archivo.to_path_buf());
    p.opciones.insert("crear".into(), "si".into());
    p
}

async fn sesion(p: &PerfilConexion) -> Box<dyn Sesion> {
    dbcontroler_motor::iniciar();
    motores::controlador(Motor::Sqlite).conectar(&DestinoConexion::directo(p.clone(), None)).await.expect("conectar")
}

/// Ejecuta y recoge todos los eventos.
async fn ejecutar(s: &mut dyn Sesion, p: &Peticion, cupo: Cupo) -> (ResumenEjecucion, Vec<EventoEjecucion>) {
    let (tx, rx) = async_channel::bounded(1024);
    let r = s.ejecutar(p, &tx, &Control::new(cupo)).await.expect("ejecutar");
    drop(tx);
    let mut v = Vec::new();
    while let Ok(e) = rx.recv().await {
        v.push(e);
    }
    (r, v)
}

fn filas(eventos: &[EventoEjecucion]) -> Vec<Vec<Valor>> {
    eventos
        .iter()
        .filter_map(|e| match e {
            EventoEjecucion::Filas { filas, .. } => Some(filas.iter().map(|f| f.to_vec()).collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect()
}

async fn crear_biblioteca(s: &mut dyn Sesion) {
    let (r, _) = ejecutar(s, &Peticion::new(BIBLIOTECA), Cupo::ilimitado()).await;
    assert!(r.sentencias.iter().all(|x| x.error.is_none()), "{:?}", r.sentencias.iter().find(|x| x.error.is_some()));
}

#[test]
fn ejecucion_y_tipos() {
    rt().block_on(async {
        let d = tempfile::tempdir().unwrap();
        let p = perfil(&d.path().join("biblioteca.sqlite"));
        let mut s = sesion(&p).await;
        let info = s.info().await.unwrap();
        assert!(info.version_texto.starts_with("SQLite 3."));
        crear_biblioteca(s.as_mut()).await;

        let mut pet = Peticion::new(
            "SELECT id, titulo, precio, publicado, disponible, portada, ficha, codigo, NULL AS nada, 1.5 AS real, paginas_x2 FROM libros ORDER BY id;
             UPDATE libros SET precio = precio + 1 WHERE id > 1;
             SELECT id AS n FROM autores WHERE 0",
        );
        pet.tamano_lote = 2;
        let (r, ev) = ejecutar(s.as_mut(), &pet, Cupo::ilimitado()).await;
        assert_eq!(r.sentencias.len(), 3);
        assert_eq!(r.sentencias[0].devueltas, 3);
        assert_eq!(r.sentencias[1].afectadas, Some(2));
        assert_eq!(r.sentencias[1].devueltas, 0);
        // Lotes de 2 filas.
        let lotes: Vec<usize> = ev.iter().filter_map(|e| if let EventoEjecucion::Filas { conjunto: 0, filas } = e { Some(filas.len()) } else { None }).collect();
        assert_eq!(lotes, vec![2, 1]);
        let EventoEjecucion::Columnas { columnas, .. } = ev.iter().find(|e| matches!(e, EventoEjecucion::Columnas { .. })).unwrap() else { unreachable!() };
        let tipos: Vec<TipoLogico> = columnas.iter().map(|c| c.tipo).collect();
        assert_eq!(&tipos[..5], &[TipoLogico::Entero, TipoLogico::Texto, TipoLogico::Decimal, TipoLogico::Fecha, TipoLogico::Booleano]);
        assert_eq!(columnas[1].tipo_servidor, "VARCHAR(200)");
        assert_eq!(columnas[1].longitud, Some(200));
        let f = filas(&ev);
        assert_eq!(f[0][1], Valor::Texto("Don Quijote de la Mancha".into()));
        assert_eq!(f[0][2], Valor::Decimal("19.95".into()));
        assert_eq!(f[0][3], Valor::Fecha(chrono::NaiveDate::from_ymd_opt(1605, 1, 16).unwrap()));
        assert_eq!(f[0][4], Valor::Booleano(true));
        assert_eq!(f[1][4], Valor::Booleano(false));
        assert_eq!(f[0][5], Valor::Binario(vec![0xCA, 0xFE]));
        assert_eq!(f[0][8], Valor::Nulo);
        assert_eq!(f[0][9], Valor::Real(1.5));
        assert_eq!(f[0][10], Valor::Entero(2752));
        // El último SELECT no devuelve filas pero sí la cabecera.
        let conjuntos = ev.iter().filter(|e| matches!(e, EventoEjecucion::Columnas { .. })).count();
        assert_eq!(conjuntos, 2);
        assert!(ev.iter().any(|e| matches!(e, EventoEjecucion::FinConjunto { conjunto: 1, filas: 0, completo: true })));

        // Errores: se informan en la sentencia y, con «Continuar», sigue.
        let mut pet = Peticion::new("SELECT * FROM no_existe; SELECT 2");
        pet.al_fallar = AlFallar::Continuar;
        let (r, _) = ejecutar(s.as_mut(), &pet, Cupo::ilimitado()).await;
        assert!(r.sentencias[0].error.as_ref().unwrap().mensaje.contains("no such table"));
        assert!(r.sentencias[1].error.is_none());
        let (r, _) = ejecutar(s.as_mut(), &Peticion::new("SELECT * FROM no_existe; SELECT 2"), Cupo::ilimitado()).await;
        assert_eq!(r.sentencias.len(), 1);

        // Parámetros y recorte de valores grandes.
        let mut pet = Peticion::new("SELECT ? AS a, ? AS b, ? AS c, ? AS d, zeroblob(5000) AS grande");
        pet.parametros = vec![Valor::Entero(7), Valor::Texto("ñ".into()), Valor::Nulo, Valor::Booleano(true)];
        pet.max_bytes_celda = 1000;
        let (_, ev) = ejecutar(s.as_mut(), &pet, Cupo::ilimitado()).await;
        let f = filas(&ev);
        assert_eq!(&f[0][..4], &[Valor::Entero(7), Valor::Texto("ñ".into()), Valor::Nulo, Valor::Entero(1)]);
        assert!(matches!(&f[0][4], Valor::Recortado(r) if r.bytes == 5000 && r.binario));

        // Tipos declarados raros: JSON, UUID y fechas con zona guardados como texto.
        let (_, ev) = ejecutar(s.as_mut(), &Peticion::new("SELECT ficha, codigo FROM libros WHERE id = 1"), Cupo::ilimitado()).await;
        let f = filas(&ev);
        assert_eq!(f[0][0], Valor::json(serde_json::json!({"tapa": "dura"})));
        assert_eq!(f[0][1], Valor::Uuid("6b1d2c3e-1111-4a2b-8c3d-000000000001".parse().unwrap()));
        s.cerrar().await.unwrap();
    });
}

#[test]
fn cupo_y_cancelacion() {
    rt().block_on(async {
        let d = tempfile::tempdir().unwrap();
        let p = perfil(&d.path().join("c.sqlite"));
        let mut s = sesion(&p).await;
        // Cupo de 1000 sobre 5000 filas: espera y luego se amplía.
        let sql = "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 5000) SELECT x FROM n";
        let (tx, rx) = async_channel::bounded(1024);
        let control = Control::new(Cupo::con(1000));
        let cupo = control.cupo.clone();
        let lector = tokio::spawn(async move {
            let mut n = 0;
            let mut esperas = 0;
            while let Ok(e) = rx.recv().await {
                match e {
                    EventoEjecucion::Filas { filas, .. } => n += filas.len(),
                    EventoEjecucion::EsperandoCupo { .. } => {
                        esperas += 1;
                        assert_eq!(n, 1000);
                        cupo.ampliar(None);
                    }
                    _ => {}
                }
            }
            (n, esperas)
        });
        let r = s.ejecutar(&Peticion::new(sql), &tx, &control).await.unwrap();
        drop(tx);
        assert_eq!(lector.await.unwrap(), (5000, 1));
        assert_eq!(r.sentencias[0].devueltas, 5000);

        // Cerrar el cupo deja el conjunto incompleto.
        let (tx, rx) = async_channel::bounded(1024);
        let control = Control::new(Cupo::con(10));
        let cupo = control.cupo.clone();
        let lector = tokio::spawn(async move {
            let mut completo = None;
            while let Ok(e) = rx.recv().await {
                match e {
                    EventoEjecucion::EsperandoCupo { .. } => cupo.cerrar(),
                    EventoEjecucion::FinConjunto { completo: c, filas, .. } => completo = Some((c, filas)),
                    _ => {}
                }
            }
            completo
        });
        s.ejecutar(&Peticion::new(sql), &tx, &control).await.unwrap();
        drop(tx);
        assert_eq!(lector.await.unwrap(), Some((false, 10)));

        // Cancelar una consulta que tarda mucho (sqlite3_interrupt).
        let lenta = "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT count(*) FROM n";
        let (tx, rx) = async_channel::bounded(16);
        let control = Control::new(Cupo::ilimitado());
        let c2 = control.cancelacion.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            c2.cancelar();
        });
        let inicio = std::time::Instant::now();
        let r = s.ejecutar(&Peticion::new(lenta), &tx, &control).await.unwrap();
        drop(tx);
        while rx.recv().await.is_ok() {}
        assert!(r.cancelada);
        assert!(inicio.elapsed() < Duration::from_secs(10));
        // La sesión sigue viva tras cancelar.
        assert!(s.viva().await);
        let (r, ev) = ejecutar(s.as_mut(), &Peticion::new("SELECT 42"), Cupo::ilimitado()).await;
        assert!(r.sentencias[0].error.is_none(), "{:?}", r.sentencias[0].error);
        assert_eq!(filas(&ev)[0][0], Valor::Entero(42));

        // Tiempo límite.
        let mut pet = Peticion::new(lenta);
        pet.tiempo_limite = Some(Duration::from_millis(200));
        let (r, _) = ejecutar(s.as_mut(), &pet, Cupo::ilimitado()).await;
        assert!(r.sentencias[0].error.as_ref().unwrap().mensaje.contains("tiempo"));
        assert!(s.viva().await);
    });
}

#[test]
fn transacciones() {
    rt().block_on(async {
        let d = tempfile::tempdir().unwrap();
        let mut p = perfil(&d.path().join("t.sqlite"));
        let mut s = sesion(&p).await;
        crear_biblioteca(s.as_mut()).await;
        // Explícitas.
        s.empezar(None).await.unwrap();
        assert!(s.en_transaccion());
        ejecutar(s.as_mut(), &Peticion::new("DELETE FROM socios WHERE dni = '12345678Z'"), Cupo::ilimitado()).await;
        s.deshacer().await.unwrap();
        assert!(!s.en_transaccion());
        let (_, ev) = ejecutar(s.as_mut(), &Peticion::new("SELECT count(*) FROM socios"), Cupo::ilimitado()).await;
        assert_eq!(filas(&ev)[0][0], Valor::Entero(1));
        // BEGIN escrito por el usuario.
        let (r, _) = ejecutar(s.as_mut(), &Peticion::new("BEGIN; INSERT INTO socios VALUES ('1A', 'Pepe')"), Cupo::ilimitado()).await;
        assert!(r.transaccion_abierta);
        let (r, _) = ejecutar(s.as_mut(), &Peticion::new("COMMIT"), Cupo::ilimitado()).await;
        assert!(!r.transaccion_abierta);
        s.cerrar().await.unwrap();

        // Sin autocommit: transacción implícita al primer cambio.
        p.autocommit = false;
        p.opciones.clear();
        let mut s = sesion(&p).await;
        let (r, _) = ejecutar(s.as_mut(), &Peticion::new("SELECT 1"), Cupo::ilimitado()).await;
        assert!(!r.transaccion_abierta);
        let (r, _) = ejecutar(s.as_mut(), &Peticion::new("UPDATE autores SET pais = 'Chile' WHERE id = 3"), Cupo::ilimitado()).await;
        assert!(r.transaccion_abierta);
        s.deshacer().await.unwrap();
        let (_, ev) = ejecutar(s.as_mut(), &Peticion::new("SELECT pais FROM autores WHERE id = 3"), Cupo::ilimitado()).await;
        assert_eq!(filas(&ev)[0][0], Valor::Texto("Argentina".into()));
        // Al cerrar con la transacción abierta, se deshace.
        ejecutar(s.as_mut(), &Peticion::new("DELETE FROM socios"), Cupo::ilimitado()).await;
        s.cerrar().await.unwrap();
        let mut s = sesion(&p).await;
        let (_, ev) = ejecutar(s.as_mut(), &Peticion::new("SELECT count(*) FROM socios"), Cupo::ilimitado()).await;
        assert_eq!(filas(&ev)[0][0], Valor::Entero(2));
        s.cerrar().await.unwrap();

        // Solo lectura: el servidor también lo impide.
        p.solo_lectura = true;
        let mut s = sesion(&p).await;
        let (r, _) = ejecutar(s.as_mut(), &Peticion::new("DELETE FROM socios WHERE dni = '1A'"), Cupo::ilimitado()).await;
        assert!(r.sentencias[0].error.is_some());
        assert!(s.info().await.unwrap().solo_lectura);
    });
}

#[test]
fn edicion_de_filas() {
    rt().block_on(async {
        let d = tempfile::tempdir().unwrap();
        let p = perfil(&d.path().join("e.sqlite"));
        let mut s = sesion(&p).await;
        crear_biblioteca(s.as_mut()).await;
        let tabla = RefTabla::new(Some("main"), "autores");
        let lote = LoteCambios {
            tabla: tabla.clone(),
            clave: vec!["id".into()],
            cambios: vec![
                CambioFila::Insertar { valores: vec![("nombre".into(), Valor::Texto("Rosalía de Castro".into())), ("pais".into(), Valor::Texto("España".into()))] },
                CambioFila::Actualizar {
                    clave: vec![("id".into(), Valor::Entero(3))],
                    cambios: vec![("pais".into(), Valor::Nulo)],
                    originales: vec![("pais".into(), Valor::Texto("Argentina".into()))],
                },
                CambioFila::Borrar { clave: vec![("id".into(), Valor::Entero(2))] },
            ],
            comprobar_originales: true,
            devolver_filas: true,
        };
        let r = s.aplicar(&lote).await.unwrap();
        assert_eq!((r.insertadas, r.actualizadas, r.borradas), (1, 1, 1));
        // RETURNING: la fila insertada con su id y la actualizada.
        assert_eq!(r.filas.len(), 2);
        assert!(r.filas[0].iter().any(|(c, v)| c == "id" && *v == Valor::Entero(4)));
        // La fila cambió entretanto: no se guarda nada.
        let lote = LoteCambios {
            tabla: tabla.clone(),
            clave: vec!["id".into()],
            cambios: vec![
                CambioFila::Insertar { valores: vec![("nombre".into(), Valor::Texto("Nadie".into()))] },
                CambioFila::Actualizar {
                    clave: vec![("id".into(), Valor::Entero(1))],
                    cambios: vec![("pais".into(), Valor::Texto("Portugal".into()))],
                    originales: vec![("pais".into(), Valor::Texto("Francia".into()))],
                },
            ],
            comprobar_originales: true,
            devolver_filas: false,
        };
        assert!(matches!(s.aplicar(&lote).await, Err(Error::FilaCambiada { esperadas: 1, afectadas: 0 })));
        let (_, ev) = ejecutar(s.as_mut(), &Peticion::new("SELECT count(*) FROM autores WHERE nombre = 'Nadie'"), Cupo::ilimitado()).await;
        assert_eq!(filas(&ev)[0][0], Valor::Entero(0));
        // Dentro de una transacción abierta se usa un punto de guardado.
        s.empezar(None).await.unwrap();
        assert!(s.aplicar(&lote).await.is_err());
        assert!(s.en_transaccion());
        s.deshacer().await.unwrap();
        s.cerrar().await.unwrap();
    });
}

#[test]
fn introspeccion_ddl_y_plan() {
    rt().block_on(async {
        let d = tempfile::tempdir().unwrap();
        let p = perfil(&d.path().join("i.sqlite"));
        let mut s = sesion(&p).await;
        crear_biblioteca(s.as_mut()).await;
        ejecutar(s.as_mut(), &Peticion::new("ANALYZE"), Cupo::ilimitado()).await;
        assert_eq!(s.bases_de_datos().await.unwrap()[0].nombre, "i.sqlite");
        let esquemas = s.esquemas(None).await.unwrap();
        assert!(esquemas.iter().any(|e| e.nombre == "main"));
        let ambito = Ambito::Esquema { base: None, esquema: "main".into() };
        let objetos = s.objetos(&ambito, &[]).await.unwrap();
        let tipo = |n: &str| objetos.iter().find(|o| o.objeto.nombre == n).map(|o| o.objeto.tipo);
        assert_eq!(tipo("libros"), Some(TipoObjeto::Tabla));
        assert_eq!(tipo("libros_disponibles"), Some(TipoObjeto::Vista));
        assert_eq!(tipo("libros_por_autor"), Some(TipoObjeto::Indice));
        assert_eq!(tipo("libros_sin_precio"), Some(TipoObjeto::Disparador));
        assert!(tipo("sqlite_stat1").is_none());
        let libros = objetos.iter().find(|o| o.objeto.nombre == "libros").unwrap();
        assert_eq!(libros.filas_aprox, Some(3));
        let solo_tablas = s.objetos(&ambito, &[TipoObjeto::Tabla]).await.unwrap();
        assert_eq!(solo_tablas.len(), 3);

        let r = RefObjeto { base: None, esquema: Some("main".into()), nombre: "libros".into(), tipo: TipoObjeto::Tabla };
        let det = s.detalle_tabla(&r).await.unwrap();
        assert_eq!(det.clave_primaria.as_ref().unwrap().columnas, vec!["id"]);
        assert!(det.columnas[0].autoincremento);
        let col = |n: &str| det.columnas.iter().find(|c| c.nombre == n).unwrap();
        assert_eq!(col("titulo").tipo_servidor, "VARCHAR(200)");
        assert_eq!(col("titulo").longitud, Some(200));
        assert!(!col("titulo").nulable);
        assert_eq!(col("precio").precision, Some(8));
        assert_eq!(col("disponible").defecto.as_deref(), Some("1"));
        assert_eq!(col("paginas_x2").generada.as_deref(), Some("paginas * 2"));
        assert_eq!(det.foraneas.len(), 1);
        assert_eq!(det.foraneas[0].destino.nombre, "autores");
        assert_eq!(det.foraneas[0].al_borrar.as_deref(), Some("CASCADE"));
        let idx = det.indices.iter().find(|i| i.nombre == "libros_por_autor").unwrap();
        assert_eq!(idx.columnas.len(), 2);
        assert!(idx.columnas[1].descendente);
        assert!(det.indices.iter().any(|i| i.unico && i.columnas[0].expresion == "isbn"));
        assert!(det.restricciones.iter().any(|r| r.tipo == TipoRestriccion::Unica && r.columnas == ["isbn"]));
        assert!(det.restricciones.iter().any(|r| r.tipo == TipoRestriccion::Comprobacion && r.expresion.as_deref() == Some("precio >= 0")));
        assert_eq!(det.disparadores[0].momento, "BEFORE");
        assert_eq!(det.disparadores[0].eventos, vec!["INSERT"]);
        assert_eq!(det.clave_de_fila(), Some(vec!["id".into()]));
        assert_eq!(det.resumen.filas_aprox, Some(3));

        let autores = RefObjeto { nombre: "autores".into(), ..r.clone() };
        let det_a = s.detalle_tabla(&autores).await.unwrap();
        assert_eq!(det_a.referenciada_por.len(), 1);
        assert_eq!(det_a.referenciada_por[0].tabla.nombre, "libros");
        let socios = RefObjeto { nombre: "socios".into(), ..r.clone() };
        let det_s = s.detalle_tabla(&socios).await.unwrap();
        assert!(det_s.clave_primaria.is_none());
        // Sin clave primaria: la restricción única no nula.
        assert_eq!(det_s.clave_de_fila(), Some(vec!["dni".into()]));
        let vista = RefObjeto { nombre: "libros_disponibles".into(), tipo: TipoObjeto::Vista, ..r.clone() };
        let det_v = s.detalle_tabla(&vista).await.unwrap();
        assert!(det_v.definicion_vista.unwrap().contains("WHERE disponible"));
        assert!(matches!(s.detalle_rutina(&r).await, Err(Error::NoSoportado { .. })));

        let ddl = s.ddl(&r).await.unwrap();
        assert!(ddl.starts_with("CREATE TABLE libros"));
        assert!(ddl.contains("CREATE INDEX libros_por_autor"));
        assert!(ddl.contains("CREATE TRIGGER libros_sin_precio"));

        let cat = s.catalogo(&Ambito::Servidor).await.unwrap();
        let t = cat.tabla(None, "LIBROS").unwrap();
        assert_eq!(t.clave_primaria(), vec!["id"]);
        assert_eq!(t.foraneas[0].destino.nombre, "autores");
        assert_eq!(t.filas_aprox, Some(3));
        assert!(cat.tabla(None, "libros_disponibles").is_some());

        assert_eq!(s.contar_filas(&r, &Control::new(Cupo::ilimitado())).await.unwrap(), 3);

        let plan = s.plan("SELECT * FROM libros l JOIN autores a ON a.id = l.autor_id ORDER BY l.titulo", false).await.unwrap();
        let mut clases = Vec::new();
        plan.raiz.recorrer(&mut |n| clases.push(n.clase));
        assert!(clases.contains(&ClaseOperacion::EscaneoCompleto), "{clases:?}");
        assert!(clases.contains(&ClaseOperacion::BusquedaIndice), "{clases:?}");
        let plan = s.plan("DELETE FROM libros", true).await.unwrap();
        assert!(plan.analizado);
        assert_eq!(s.contar_filas(&r, &Control::new(Cupo::ilimitado())).await.unwrap(), 3);
        s.cerrar().await.unwrap();
    });
}

#[test]
fn errores_de_conexion() {
    rt().block_on(async {
        let d = tempfile::tempdir().unwrap();
        let mut p = perfil(&d.path().join("no-existe.sqlite"));
        p.opciones.clear();
        let r = motores::controlador(Motor::Sqlite).conectar(&DestinoConexion::directo(p, None)).await;
        assert!(matches!(r, Err(Error::Conexion(m)) if m.contains("no existe")));
    });
}

// ───────────────────────────── Fachada ─────────────────────────────

fn servicio(d: &std::path::Path) -> (Servicio, async_channel::Receiver<EventoServicio>, Arc<LlaveroMemoria>) {
    let llavero = Arc::new(LlaveroMemoria::new());
    let config = ConfigServicio {
        rutas: Rutas::en(&d.join("perfil")),
        llavero: llavero.clone(),
        hilos: 2,
        capacidad_eventos: 8,
        maximo_historial: 100,
    };
    let (s, e) = Servicio::iniciar(config).unwrap();
    (s, e, llavero)
}

fn recoger(e: dbcontroler_motor::fachada::Ejecucion) -> (ResumenEjecucion, Vec<EventoEjecucion>) {
    let mut v = Vec::new();
    while let Ok(x) = e.eventos.recv_blocking() {
        v.push(x);
    }
    (e.fin.esperar_bloqueando().unwrap(), v)
}

#[test]
fn fachada_completa() {
    let d = tempfile::tempdir().unwrap();
    let (s, eventos, llavero) = servicio(d.path());
    let mut p = perfil(&d.path().join("fachada.sqlite"));
    // Perfiles con secretos en el llavero simulado.
    let lista = s.guardar_perfil(p.clone(), SecretosPerfil { base: Some(Secreto::new("clave")), ..Default::default() }).esperar_bloqueando().unwrap();
    assert_eq!(lista.len(), 1);
    let clave = ClaveSecreto { conexion: p.id, tipo: TipoSecreto::Base };
    assert_eq!(futures::executor::block_on(llavero.leer(&clave)).unwrap().unwrap().exponer(), "clave");
    assert!(!std::fs::read_to_string(s.rutas().conexiones()).unwrap().contains("clave\""));
    let mut mal = p.clone();
    mal.nombre.clear();
    assert!(s.guardar_perfil(mal, SecretosPerfil::default()).esperar_bloqueando().is_err());
    assert!(s.probar(p.clone(), SecretosPerfil::default()).esperar_bloqueando().unwrap().version_texto.starts_with("SQLite"));

    let c = s.abrir(p.id).esperar_bloqueando().unwrap();
    let (r, _) = recoger(s.ejecutar(c.id, Peticion::new(BIBLIOTECA), Cupo::ilimitado()));
    assert!(r.sentencias.iter().all(|x| x.error.is_none()));
    let (r, ev) = recoger(s.ejecutar(c.id, Peticion::new("SELECT titulo FROM libros ORDER BY id"), Cupo::con(1000)));
    assert_eq!(r.sentencias[0].devueltas, 3);
    assert_eq!(filas(&ev)[2][0], Valor::Texto("Ficciones".into()));
    // Peligrosa sin confirmar.
    let e = s.ejecutar(c.id, Peticion::new("DELETE FROM socios"), Cupo::ilimitado());
    assert!(matches!(e.fin.esperar_bloqueando(), Err(Error::RequiereConfirmacion(_))));
    // Metadatos en su propia sesión mientras la de trabajo está ocupada.
    let objetos = s.objetos(c.id, Ambito::Esquema { base: None, esquema: "main".into() }, vec![TipoObjeto::Tabla]).esperar_bloqueando().unwrap();
    assert_eq!(objetos.len(), 3);
    let r = RefObjeto { base: None, esquema: Some("main".into()), nombre: "libros".into(), tipo: TipoObjeto::Tabla };
    assert_eq!(s.detalle_tabla(c.id, r.clone()).esperar_bloqueando().unwrap().columnas.len(), 12);
    assert!(s.ddl(c.id, r.clone()).esperar_bloqueando().unwrap().contains("CREATE TABLE"));
    let (n, _) = s.contar_filas(c.id, r.clone());
    assert_eq!(n.esperar_bloqueando().unwrap(), 3);
    // Catálogo con caché en disco.
    let cat = s.catalogo(c.id, Ambito::Servidor, false).esperar_bloqueando().unwrap();
    assert!(cat.tabla(None, "autores").is_some());
    let cat2 = s.catalogo(c.id, Ambito::Servidor, true).esperar_bloqueando().unwrap();
    assert_eq!(cat.tablas.len(), cat2.tablas.len());
    assert!(std::fs::read_dir(s.rutas().catalogos()).unwrap().count() >= 1);
    // Transacciones y edición desde la fachada.
    s.empezar(c.id, None).esperar_bloqueando().unwrap();
    let lote = LoteCambios {
        tabla: RefTabla::new(Some("main"), "socios"),
        clave: vec!["dni".into()],
        cambios: vec![CambioFila::Insertar { valores: vec![("dni".into(), Valor::Texto("9Z".into()))] }],
        comprobar_originales: false,
        devolver_filas: false,
    };
    assert_eq!(s.aplicar(c.id, lote, false).esperar_bloqueando().unwrap().insertadas, 1);
    s.deshacer(c.id).esperar_bloqueando().unwrap();
    let plan = s.plan(c.id, "SELECT * FROM libros WHERE id = 1".into(), false, None).esperar_bloqueando().unwrap();
    assert_eq!(plan.raiz.clase, ClaseOperacion::BusquedaIndice);

    // Exportar, importar, volcar y restaurar.
    let csv = d.path().join("autores.csv");
    let t = s.exportar(
        c.id,
        OrigenExportacion::Tabla(RefObjeto { nombre: "autores".into(), ..r.clone() }),
        OpcionesExportacion::new(Formato::Csv, Dialecto::Sqlite),
        csv.clone(),
        None,
    );
    assert_eq!(t.fin.esperar_bloqueando().unwrap(), 3);
    assert!(std::fs::read_to_string(&csv).unwrap().contains("Jorge Luis Borges"));
    let (_, _) = recoger(s.ejecutar(c.id, Peticion::new("CREATE TABLE autores2 (id INTEGER PRIMARY KEY, nombre TEXT NOT NULL, pais TEXT)"), Cupo::ilimitado()));
    std::fs::write(d.path().join("extra.csv"), "id;nombre;pais\n10;Gabriela Mistral;Chile\nx;Mal;Ninguno\n11;;Perú\n12;Julio Cortázar;\n").unwrap();
    let plan_imp = PlanImportacion {
        archivo: d.path().join("extra.csv"),
        opciones: OpcionesImportacion {
            formato: Formato::Csv,
            csv: OpcionesCsv { separador: b';', ..Default::default() },
            hoja: None,
            saltar: 0,
            binario: Default::default(),
        },
        destino: RefTabla::new(Some("main"), "autores2"),
        correspondencias: vec![("id".into(), Some(0)), ("nombre".into(), Some(1)), ("pais".into(), Some(2))],
        crear: None,
        vaciar: false,
        filas_por_lote: 2,
        al_fallar: AlFallarFila::Saltar,
    };
    let inf = s.importar(c.id, plan_imp.clone()).fin.esperar_bloqueando().unwrap();
    assert_eq!(inf.leidas, 4);
    assert_eq!(inf.insertadas, 2);
    // Fila 3 («x» no es entero) y fila 4 (nombre vacío = NULL en columna NOT NULL).
    assert_eq!(inf.saltadas.iter().map(|x| x.0).collect::<Vec<_>>(), vec![3, 4], "{:?}", inf.saltadas);
    // Con «Detener» no se guarda nada.
    let detener = PlanImportacion { al_fallar: AlFallarFila::Detener, vaciar: true, ..plan_imp };
    assert!(s.importar(c.id, detener).fin.esperar_bloqueando().is_err());
    let (_, ev) = recoger(s.ejecutar(c.id, Peticion::new("SELECT count(*) FROM autores2"), Cupo::ilimitado()));
    assert_eq!(filas(&ev)[0][0], Valor::Entero(2));

    let volcado = d.path().join("volcado.sql");
    let opciones = OpcionesVolcado {
        objetos: vec![],
        estructura: true,
        datos: true,
        borrar_antes: true,
        filas_por_insert: 2,
        transaccion: true,
        destino: volcado.clone(),
        base: None,
    };
    let inf = s.volcar(c.id, opciones).fin.esperar_bloqueando().unwrap();
    assert_eq!(inf.filas, 3 + 3 + 1 + 2);
    let texto = std::fs::read_to_string(&volcado).unwrap();
    // «autores» antes que «libros», que la referencia.
    assert!(texto.find("CREATE TABLE autores (").unwrap() < texto.find("CREATE TABLE libros").unwrap());
    assert!(texto.contains("X'CAFE'"));

    // Restaurar el volcado en una base nueva.
    let mut q = perfil(&d.path().join("restaurada.sqlite"));
    q.nombre = "Restaurada".into();
    s.guardar_perfil(q.clone(), SecretosPerfil::default()).esperar_bloqueando().unwrap();
    let c2 = s.abrir(q.id).esperar_bloqueando().unwrap();
    let inf = s
        .restaurar(c2.id, OpcionesRestauracion { origen: volcado, continuar_si_falla: false, transaccion: false, base: None })
        .fin
        .esperar_bloqueando()
        .unwrap();
    assert!(inf.errores.is_empty(), "{:?}", inf.errores);
    let (_, ev) = recoger(s.ejecutar(c2.id, Peticion::new("SELECT titulo, portada FROM libros WHERE id = 1"), Cupo::ilimitado()));
    assert_eq!(filas(&ev)[0], vec![Valor::Texto("Don Quijote de la Mancha".into()), Valor::Binario(vec![0xCA, 0xFE])]);

    // Historial (las internas no cuentan).
    let h = s.historial(FiltroHistorial { texto: Some("SELECT * FROM main.autores".into()), ..Default::default() }).esperar_bloqueando().unwrap();
    assert!(h.is_empty(), "las exportaciones no van al historial");
    let h = s.historial(FiltroHistorial { conexion: Some(p.id), ..Default::default() }).esperar_bloqueando().unwrap();
    assert!(h.iter().any(|e| e.sql.contains("SELECT titulo FROM libros")));
    assert!(std::iter::from_fn(|| eventos.try_recv().ok()).any(|e| matches!(e, EventoServicio::Historial(_))));

    // Producción y solo lectura.
    p.entorno = Entorno::Produccion;
    s.guardar_perfil(p.clone(), SecretosPerfil::default()).esperar_bloqueando().unwrap();
    let c3 = s.abrir(p.id).esperar_bloqueando().unwrap();
    let e = s.ejecutar(c3.id, Peticion::new("UPDATE autores SET pais = 'X' WHERE id = 1"), Cupo::ilimitado());
    assert!(matches!(e.fin.esperar_bloqueando(), Err(Error::RequiereConfirmacion(_))));
    s.cerrar(c3.id).esperar_bloqueando().unwrap();
    assert!(matches!(s.empezar(c3.id, None).esperar_bloqueando(), Err(Error::SesionCerrada)));

    // Reconectar conserva el id.
    let info = s.reconectar(c.id).esperar_bloqueando().unwrap();
    assert!(info.version_texto.starts_with("SQLite"));
    let (r, _) = recoger(s.ejecutar(c.id, Peticion::new("SELECT 1"), Cupo::ilimitado()));
    assert!(r.sentencias[0].error.is_none());

    // Borrar el perfil borra sus secretos.
    s.borrar_perfil(p.id).esperar_bloqueando().unwrap();
    assert!(futures::executor::block_on(llavero.leer(&clave)).unwrap().is_none());
    s.apagar();
}

#[test]
fn fachada_pregunta_la_contrasena() {
    let d = tempfile::tempdir().unwrap();
    let (s, eventos, llavero) = servicio(d.path());
    let mut p = perfil(&d.path().join("p.sqlite"));
    p.autenticacion = Autenticacion::Llavero;
    s.guardar_perfil(p.clone(), SecretosPerfil::default()).esperar_bloqueando().unwrap();
    // La interfaz contesta a la pregunta y pide guardarla.
    let respondedor = std::thread::spawn(move || {
        while let Ok(e) = eventos.recv_blocking() {
            if let EventoServicio::Pregunta(Pregunta::Secreto { respuesta, mensaje, .. }) = e {
                assert!(mensaje.contains("Biblioteca"));
                let _ = respuesta.send(Some((Secreto::new("secreta"), true)));
                return true;
            }
        }
        false
    });
    let c = s.abrir(p.id).esperar_bloqueando().unwrap();
    assert!(respondedor.join().unwrap());
    let clave = ClaveSecreto { conexion: p.id, tipo: TipoSecreto::Base };
    assert_eq!(futures::executor::block_on(llavero.leer(&clave)).unwrap().unwrap().exponer(), "secreta");
    s.cerrar(c.id).esperar_bloqueando().unwrap();
    s.apagar();
}

#[test]
fn bases_adjuntas_en_todas_las_sesiones() {
    // Una base adjunta con ATTACH en el editor (sesión de trabajo) también la
    // ven la sesión de metadatos, los trabajos y la sesión tras reconectar; y
    // una tabla de la base adjunta no se confunde con la de main del mismo
    // nombre.
    let d = tempfile::tempdir().unwrap();
    let (s, _eventos, _) = servicio(d.path());
    let p = perfil(&d.path().join("principal.sqlite"));
    s.guardar_perfil(p.clone(), SecretosPerfil::default()).esperar_bloqueando().unwrap();
    let c = s.abrir(p.id).esperar_bloqueando().unwrap();
    let otra = d.path().join("historico.sqlite");
    let mut q = Peticion::new(format!(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t VALUES (1, 'main');\
         ATTACH DATABASE '{}' AS hist;\
         CREATE TABLE hist.t (id INTEGER PRIMARY KEY, v TEXT, extra INTEGER); INSERT INTO hist.t VALUES (1, 'hist', 0)",
        otra.display()
    ));
    q.confirmada = true;
    let (r, _) = recoger(s.ejecutar(c.id, q, Cupo::ilimitado()));
    assert!(r.sentencias.iter().all(|x| x.error.is_none()), "{:?}", r.sentencias);
    let h = RefObjeto { base: None, esquema: Some("hist".into()), nombre: "t".into(), tipo: TipoObjeto::Tabla };
    assert_eq!(s.detalle_tabla(c.id, h.clone()).esperar_bloqueando().unwrap().columnas.len(), 3);
    assert!(s.esquemas(c.id, None).esperar_bloqueando().unwrap().iter().any(|e| e.nombre == "hist"));
    let csv = d.path().join("hist.csv");
    let n = s
        .exportar(c.id, OrigenExportacion::Tabla(h.clone()), OpcionesExportacion::new(Formato::Csv, Dialecto::Sqlite), csv.clone(), None)
        .fin
        .esperar_bloqueando()
        .unwrap();
    assert_eq!(n, 1);
    assert!(std::fs::read_to_string(&csv).unwrap().contains("hist"));
    // Edición de la tabla adjunta: cambia esa y no la de main.
    let lote = LoteCambios {
        tabla: RefTabla::new(Some("hist"), "t"),
        clave: vec!["id".into()],
        cambios: vec![CambioFila::Actualizar { clave: vec![("id".into(), Valor::Entero(1))], cambios: vec![("v".into(), Valor::Texto("cambiada".into()))], originales: vec![] }],
        comprobar_originales: false,
        devolver_filas: false,
    };
    assert_eq!(s.aplicar(c.id, lote, false).esperar_bloqueando().unwrap().actualizadas, 1);
    let (_, ev) = recoger(s.ejecutar(c.id, Peticion::new("SELECT (SELECT v FROM main.t), (SELECT v FROM hist.t)"), Cupo::ilimitado()));
    assert_eq!(filas(&ev)[0], vec![Valor::Texto("main".into()), Valor::Texto("cambiada".into())]);
    // Tras reconectar, la base adjunta sigue ahí.
    s.reconectar(c.id).esperar_bloqueando().unwrap();
    let (_, ev) = recoger(s.ejecutar(c.id, Peticion::new("SELECT v FROM hist.t"), Cupo::ilimitado()));
    assert_eq!(filas(&ev)[0][0], Valor::Texto("cambiada".into()));
}
