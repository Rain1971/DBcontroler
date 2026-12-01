//! Catálogo de una tienda de ejemplo para las pruebas de la interfaz.

use dbcontroler_motor::Dialecto;
use dbcontroler_motor::sql::{Catalogo, ColumnaCat, ForaneaCat, RefTabla, TablaCat, TipoTablaCat};

fn col(nombre: &str, tipo: &str, pk: bool) -> ColumnaCat {
    ColumnaCat { nombre: nombre.into(), tipo: tipo.into(), nulable: !pk, en_clave_primaria: pk, comentario: None }
}

fn fk(columna: &str, destino: &str) -> ForaneaCat {
    ForaneaCat { nombre: None, columnas: vec![columna.into()], destino: RefTabla::new(None, destino), columnas_destino: vec!["id".into()] }
}

fn tabla(nombre: &str, columnas: Vec<ColumnaCat>, foraneas: Vec<ForaneaCat>) -> TablaCat {
    TablaCat { tabla: RefTabla::new(None, nombre), tipo: TipoTablaCat::Tabla, columnas, foraneas, filas_aprox: Some(100), comentario: None }
}

pub fn tienda() -> Catalogo {
    Catalogo {
        dialecto: Dialecto::Sqlite,
        base: None,
        ruta_busqueda: vec![],
        esquema_por_defecto: None,
        esquemas: vec![],
        tablas: vec![
            tabla("clientes", vec![col("id", "INTEGER", true), col("nombre", "TEXT", false), col("pais", "TEXT", false)], vec![]),
            tabla("productos", vec![col("id", "INTEGER", true), col("nombre", "TEXT", false), col("precio", "DECIMAL(10,2)", false)], vec![]),
            tabla(
                "pedidos",
                vec![col("id", "INTEGER", true), col("cliente_id", "INTEGER", false), col("fecha", "DATE", false), col("total", "DECIMAL(10,2)", false)],
                vec![fk("cliente_id", "clientes")],
            ),
            tabla(
                "lineas_pedido",
                vec![col("pedido_id", "INTEGER", true), col("producto_id", "INTEGER", false), col("cantidad", "INTEGER", false)],
                vec![fk("pedido_id", "pedidos"), fk("producto_id", "productos")],
            ),
        ],
        rutinas: vec![],
    }
}
