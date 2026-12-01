//! Datos de demostración para probar la interfaz y hacer las capturas de la
//! documentación: una base SQLite de una tienda (categorías, productos,
//! clientes, pedidos y líneas) y otra de una biblioteca (autores, libros,
//! socios y préstamos), con datos inventados, y los perfiles de conexión
//! que apuntan a ellas.
//!
//! Uso:
//!
//! ```sh
//! cargo run -p dbcontroler-gui --example datos_ejemplo -- /tmp/demo
//! XDG_CONFIG_HOME=/tmp/demo/config XDG_DATA_HOME=/tmp/demo/datos \
//!   XDG_CACHE_HOME=/tmp/demo/cache dbcontroler --aislado
//! ```
//!
//! Si están definidas `DBC_TEST_PG` o `DBC_TEST_MYSQL`
//! (`motor://usuario:clave@127.0.0.1:puerto/base`, servidores privados de
//! prueba), crea también allí la tienda y sus perfiles, e imprime la
//! variable `DBCONTROLER_CLAVES` para sembrar el llavero en memoria del
//! modo aislado.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dbcontroler_motor::ejecucion::{Cupo, EventoEjecucion, Peticion};
use dbcontroler_motor::fachada::{ConfigServicio, Servicio};
use dbcontroler_motor::perfil::{Autenticacion, Entorno, ModoTls, PerfilConexion};
use dbcontroler_motor::rutas::Rutas;
use dbcontroler_motor::secretos::{LlaveroMemoria, Secreto, SecretosPerfil};
use dbcontroler_motor::{Dialecto, Motor};

/// Generador pseudoaleatorio sencillo y repetible.
struct Azar(u64);

impl Azar {
    fn siguiente(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn entre(&mut self, a: u64, b: u64) -> u64 {
        a + self.siguiente() % (b - a + 1)
    }
    fn elegir<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[(self.siguiente() % v.len() as u64) as usize]
    }
}

const NOMBRES: [&str; 24] = [
    "Lucía", "Hugo", "Martina", "Mateo", "Sofía", "Leo", "Valeria", "Daniel", "Paula", "Pablo", "Julia", "Álvaro", "Carmen", "Diego",
    "Irene", "Marcos", "Elena", "Adrián", "Noa", "Javier", "Sara", "Iker", "Alba", "Bruno",
];
const APELLIDOS: [&str; 20] = [
    "García", "Martín", "López", "Sánchez", "Gómez", "Ruiz", "Díaz", "Moreno", "Muñoz", "Álvarez", "Romero", "Navarro", "Torres",
    "Domínguez", "Vázquez", "Ramos", "Gil", "Serrano", "Blanco", "Molina",
];
const CIUDADES: [(&str, &str); 12] = [
    ("Madrid", "ES"), ("Sevilla", "ES"), ("Valencia", "ES"), ("Bilbao", "ES"), ("Zaragoza", "ES"), ("Málaga", "ES"),
    ("Lisboa", "PT"), ("Oporto", "PT"), ("Lyon", "FR"), ("Burdeos", "FR"), ("Milán", "IT"), ("Ciudad de México", "MX"),
];
const CATEGORIAS: [&str; 6] = ["Café", "Té e infusiones", "Chocolate", "Menaje", "Libros de cocina", "Regalos"];
const PRODUCTOS: [&str; 18] = [
    "Café de Colombia", "Café de Etiopía", "Espresso intenso", "Té verde sencha", "Rooibos con vainilla", "Manzanilla de Mahón",
    "Chocolate 70 %", "Bombones surtidos", "Cacao puro", "Taza de cerámica", "Cafetera italiana", "Molinillo manual",
    "Recetas de siempre", "Cocina de mercado", "Repostería fácil", "Cesta de regalo", "Tarjeta regalo", "Lote degustación",
];
const ESTADOS: [&str; 4] = ["entregado", "entregado", "enviado", "pendiente"];

fn esquema_tienda() -> String {
    "CREATE TABLE categorias (
    id INTEGER PRIMARY KEY,
    nombre VARCHAR(60) NOT NULL UNIQUE
);
CREATE TABLE productos (
    id INTEGER PRIMARY KEY,
    categoria_id INTEGER NOT NULL REFERENCES categorias (id),
    nombre VARCHAR(80) NOT NULL,
    precio DECIMAL(10,2) NOT NULL,
    existencias INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE clientes (
    id INTEGER PRIMARY KEY,
    nombre VARCHAR(80) NOT NULL,
    email VARCHAR(120),
    ciudad VARCHAR(60),
    pais CHAR(2) NOT NULL,
    alta DATE NOT NULL
);
CREATE TABLE pedidos (
    id INTEGER PRIMARY KEY,
    cliente_id INTEGER NOT NULL REFERENCES clientes (id),
    fecha DATE NOT NULL,
    estado VARCHAR(20) NOT NULL,
    total DECIMAL(10,2) NOT NULL
);
CREATE TABLE lineas_pedido (
    pedido_id INTEGER NOT NULL REFERENCES pedidos (id),
    linea INTEGER NOT NULL,
    producto_id INTEGER NOT NULL REFERENCES productos (id),
    cantidad INTEGER NOT NULL,
    precio DECIMAL(10,2) NOT NULL,
    PRIMARY KEY (pedido_id, linea)
);
CREATE INDEX ix_pedidos_cliente ON pedidos (cliente_id);
CREATE INDEX ix_pedidos_fecha ON pedidos (fecha);
CREATE VIEW ventas_por_pais AS
SELECT c.pais, COUNT(*) AS pedidos, SUM(p.total) AS importe
FROM pedidos p JOIN clientes c ON c.id = p.cliente_id
GROUP BY c.pais;
"
    .into()
}

fn texto(t: &str) -> String {
    format!("'{}'", t.replace('\'', "''"))
}

/// Sentencias INSERT de la tienda, en lotes.
fn datos_tienda() -> Vec<String> {
    let mut a = Azar(0x5eed_1234_abcd);
    let mut s = Vec::new();
    s.push(format!(
        "INSERT INTO categorias (id, nombre) VALUES {}",
        CATEGORIAS.iter().enumerate().map(|(i, c)| format!("({}, {})", i + 1, texto(c))).collect::<Vec<_>>().join(", ")
    ));
    let mut precios = Vec::new();
    let filas: Vec<String> = PRODUCTOS
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let precio = a.entre(350, 4990) as f64 / 100.0;
            precios.push(precio);
            format!("({}, {}, {}, {:.2}, {})", i + 1, i / 3 + 1, texto(p), precio, a.entre(0, 400))
        })
        .collect();
    s.push(format!("INSERT INTO productos (id, categoria_id, nombre, precio, existencias) VALUES {}", filas.join(", ")));
    let mut clientes = Vec::new();
    for id in 1..=240 {
        let n = a.elegir(&NOMBRES);
        let ap = a.elegir(&APELLIDOS);
        let (ciudad, pais) = CIUDADES[(a.siguiente() % CIUDADES.len() as u64) as usize];
        let email = if a.entre(0, 9) == 0 {
            "NULL".to_string()
        } else {
            texto(&format!("{}.{}{}@ejemplo.org", quitar_tildes(n), quitar_tildes(ap), id).to_lowercase())
        };
        let alta = format!("2024-{:02}-{:02}", a.entre(1, 12), a.entre(1, 28));
        clientes.push(format!("({id}, {}, {email}, {}, '{pais}', '{alta}')", texto(&format!("{n} {ap}")), texto(ciudad)));
    }
    for trozo in clientes.chunks(80) {
        s.push(format!("INSERT INTO clientes (id, nombre, email, ciudad, pais, alta) VALUES {}", trozo.join(", ")));
    }
    let mut pedidos = Vec::new();
    let mut lineas = Vec::new();
    for id in 1..=2400u64 {
        let cliente = a.entre(1, 240);
        let fecha = format!("{}-{:02}-{:02}", if a.entre(0, 2) == 0 { 2024 } else { 2025 }, a.entre(1, 12), a.entre(1, 28));
        let n = a.entre(1, 4);
        let mut total = 0.0;
        for l in 1..=n {
            let p = a.entre(1, PRODUCTOS.len() as u64);
            let cant = a.entre(1, 5);
            let precio = precios[(p - 1) as usize];
            total += precio * cant as f64;
            lineas.push(format!("({id}, {l}, {p}, {cant}, {precio:.2})"));
        }
        pedidos.push(format!("({id}, {cliente}, '{fecha}', '{}', {total:.2})", a.elegir(&ESTADOS)));
    }
    for trozo in pedidos.chunks(400) {
        s.push(format!("INSERT INTO pedidos (id, cliente_id, fecha, estado, total) VALUES {}", trozo.join(", ")));
    }
    for trozo in lineas.chunks(500) {
        s.push(format!("INSERT INTO lineas_pedido (pedido_id, linea, producto_id, cantidad, precio) VALUES {}", trozo.join(", ")));
    }
    s
}

fn quitar_tildes(t: &str) -> String {
    t.chars()
        .map(|c| match c {
            'á' | 'Á' => 'a',
            'é' | 'É' => 'e',
            'í' | 'Í' => 'i',
            'ó' | 'Ó' => 'o',
            'ú' | 'Ú' => 'u',
            'ñ' | 'Ñ' => 'n',
            c => c,
        })
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn biblioteca() -> String {
    let mut a = Azar(0xb1b1_0007);
    let autores = [
        ("Ana Lorente", "ES", 1961), ("Tomás Ibarra", "MX", 1948), ("Clara Montes", "AR", 1975), ("Rui Almeida", "PT", 1982),
        ("Inés Barral", "ES", 1990), ("Julio Esparza", "CL", 1955),
    ];
    let titulos = [
        "El faro del norte", "Cartas desde el sur", "La casa de las moras", "Mapas de agua", "El último tranvía",
        "Café para dos", "Las horas lentas", "Un verano en Oporto", "El jardín de piedra", "Cuaderno de bitácora",
        "La biblioteca dormida", "Viento de levante",
    ];
    let mut s = String::from(
        "CREATE TABLE autores (id INTEGER PRIMARY KEY, nombre TEXT NOT NULL, pais TEXT, nacimiento INTEGER);
CREATE TABLE libros (id INTEGER PRIMARY KEY, autor_id INTEGER NOT NULL REFERENCES autores (id), titulo TEXT NOT NULL, publicado INTEGER, paginas INTEGER);
CREATE TABLE socios (id INTEGER PRIMARY KEY, nombre TEXT NOT NULL, email TEXT, alta DATE NOT NULL);
CREATE TABLE prestamos (id INTEGER PRIMARY KEY, libro_id INTEGER NOT NULL REFERENCES libros (id), socio_id INTEGER NOT NULL REFERENCES socios (id), salida DATE NOT NULL, devuelto DATE);
",
    );
    for (i, (n, p, y)) in autores.iter().enumerate() {
        s.push_str(&format!("INSERT INTO autores VALUES ({}, {}, '{p}', {y});\n", i + 1, texto(n)));
    }
    for (i, t) in titulos.iter().enumerate() {
        s.push_str(&format!("INSERT INTO libros VALUES ({}, {}, {}, {}, {});\n", i + 1, i % autores.len() + 1, texto(t), a.entre(1980, 2024), a.entre(120, 640)));
    }
    for id in 1..=60 {
        let n = format!("{} {}", a.elegir(&NOMBRES), a.elegir(&APELLIDOS));
        s.push_str(&format!("INSERT INTO socios VALUES ({id}, {}, NULL, '2023-{:02}-{:02}');\n", texto(&n), a.entre(1, 12), a.entre(1, 28)));
    }
    for id in 1..=300 {
        let devuelto = if a.entre(0, 4) == 0 { "NULL".to_string() } else { format!("'2025-{:02}-{:02}'", a.entre(6, 12), a.entre(1, 28)) };
        s.push_str(&format!(
            "INSERT INTO prestamos VALUES ({id}, {}, {}, '2025-{:02}-{:02}', {devuelto});\n",
            a.entre(1, titulos.len() as u64),
            a.entre(1, 60),
            a.entre(1, 5),
            a.entre(1, 28)
        ));
    }
    s
}

/// Ejecuta un script y devuelve los errores.
fn ejecutar(servicio: &Servicio, id: dbcontroler_motor::fachada::IdConexion, sql: &str) -> Vec<String> {
    let mut p = Peticion::new(sql);
    p.confirmada = true;
    let e = servicio.ejecutar(id, p, Cupo::ilimitado());
    let mut errores = Vec::new();
    while let Ok(ev) = e.eventos.recv_blocking() {
        if let EventoEjecucion::FinSentencia(r) = ev
            && let Some(err) = r.error
        {
            errores.push(err.mensaje);
        }
    }
    if let Err(x) = e.fin.esperar_bloqueando() {
        errores.push(x.to_string());
    }
    errores
}

/// Datos de una URL `motor://usuario:clave@host:puerto/base`.
fn leer_url(u: &str) -> Option<(String, String, String, u16, String)> {
    let (_, resto) = u.split_once("://")?;
    let (cred, resto) = resto.split_once('@')?;
    let (usuario, clave) = cred.split_once(':')?;
    let (hp, base) = resto.split_once('/')?;
    let (host, puerto) = hp.split_once(':')?;
    Some((usuario.into(), clave.into(), host.into(), puerto.parse().ok()?, base.into()))
}

fn main() {
    let carpeta = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("Uso: datos_ejemplo <carpeta>");
        std::process::exit(2);
    }));
    std::fs::create_dir_all(&carpeta).expect("crear la carpeta");
    let carpeta = carpeta.canonicalize().expect("ruta");
    let rutas = Rutas {
        config: carpeta.join("config").join("dbcontroler"),
        datos: carpeta.join("datos").join("dbcontroler"),
        cache: carpeta.join("cache").join("dbcontroler"),
    };
    let bases = carpeta.join("bases");
    std::fs::create_dir_all(&bases).expect("crear bases");
    for f in ["tienda.sqlite", "biblioteca.sqlite"] {
        let _ = std::fs::remove_file(bases.join(f));
    }
    let _ = std::fs::remove_file(rutas.conexiones());
    let (servicio, _eventos) = Servicio::iniciar(ConfigServicio {
        rutas: rutas.clone(),
        llavero: Arc::new(LlaveroMemoria::new()),
        hilos: 2,
        capacidad_eventos: 32,
        maximo_historial: 100,
    })
    .expect("servicio");

    let mut claves = Vec::new();
    let mut crear = |nombre: &str, motor: Motor, archivo: Option<&Path>, url: Option<&str>, entorno: Entorno, carpeta_perfil: &str| -> Option<PerfilConexion> {
        let mut p = PerfilConexion::nuevo(nombre, motor);
        p.entorno = entorno;
        p.carpeta = carpeta_perfil.into();
        let mut s = SecretosPerfil::default();
        if let Some(a) = archivo {
            p.archivo = Some(a.to_path_buf());
            // SQLite crea el archivo al conectar.
            p.opciones.insert("crear".into(), "sí".into());
        }
        if let Some(u) = url {
            let (usuario, clave, host, puerto, base) = leer_url(u)?;
            p.host = host;
            p.puerto = Some(puerto);
            p.base = base;
            p.usuario = usuario;
            p.autenticacion = Autenticacion::Llavero;
            p.tls.modo = ModoTls::Desactivado;
            claves.push(format!("{}={clave}", p.id));
            s.base = Some(Secreto::new(clave));
        }
        servicio.guardar_perfil(p.clone(), s).esperar_bloqueando().map_err(|e| eprintln!("perfil «{nombre}»: {e}")).ok()?;
        Some(p)
    };
    let tienda = crear("Tienda (demostración)", Motor::Sqlite, Some(&bases.join("tienda.sqlite")), None, Entorno::Desarrollo, "");
    let biblio = crear("Biblioteca", Motor::Sqlite, Some(&bases.join("biblioteca.sqlite")), None, Entorno::Pruebas, "");
    let mut servidores = Vec::new();
    if let Ok(u) = std::env::var("DBC_TEST_PG") {
        servidores.extend(crear("Tienda en PostgreSQL", Motor::Postgres, None, Some(&u), Entorno::Produccion, "Servidores de prueba"));
    }
    if let Ok(u) = std::env::var("DBC_TEST_MYSQL") {
        servidores.extend(crear("Tienda en MariaDB", Motor::MariaDb, None, Some(&u), Entorno::Pruebas, "Servidores de prueba"));
    }

    let poblar = |p: &PerfilConexion, script: &str| {
        let c = match servicio.abrir(p.id).esperar_bloqueando() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("no se pudo abrir «{}»: {e}", p.nombre);
                return;
            }
        };
        let mut errores = ejecutar(&servicio, c.id, script);
        if p.motor != Motor::Sqlite || script.contains("categorias") {
            for s in datos_tienda() {
                errores.extend(ejecutar(&servicio, c.id, &s));
            }
        }
        let _ = servicio.cerrar(c.id).esperar_bloqueando();
        if errores.is_empty() {
            println!("«{}» lista", p.nombre);
        } else {
            eprintln!("«{}»: {}", p.nombre, errores.join("; "));
        }
    };
    if let Some(p) = &tienda {
        poblar(p, &esquema_tienda());
    }
    if let Some(p) = &biblio {
        let c = servicio.abrir(p.id).esperar_bloqueando().expect("abrir biblioteca");
        let e = ejecutar(&servicio, c.id, &biblioteca());
        let _ = servicio.cerrar(c.id).esperar_bloqueando();
        if e.is_empty() {
            println!("«{}» lista", p.nombre);
        } else {
            eprintln!("biblioteca: {}", e.join("; "));
        }
    }
    for p in &servidores {
        // Limpieza de una ejecución anterior.
        if let Ok(c) = servicio.abrir(p.id).esperar_bloqueando() {
            let _ = ejecutar(&servicio, c.id, "DROP VIEW IF EXISTS ventas_por_pais;\nDROP TABLE IF EXISTS lineas_pedido;\nDROP TABLE IF EXISTS pedidos;\nDROP TABLE IF EXISTS clientes;\nDROP TABLE IF EXISTS productos;\nDROP TABLE IF EXISTS categorias;");
            let _ = servicio.cerrar(c.id).esperar_bloqueando();
        }
        poblar(p, &esquema_tienda());
    }
    let _ = Dialecto::Sqlite;
    servicio.apagar();
    println!("\nPerfiles en {}", rutas.conexiones().display());
    println!(
        "Para abrir la interfaz con estos datos:\n  XDG_CONFIG_HOME={0}/config XDG_DATA_HOME={0}/datos XDG_CACHE_HOME={0}/cache dbcontroler --aislado",
        carpeta.display()
    );
    if !claves.is_empty() {
        println!("  DBCONTROLER_CLAVES='{}'", claves.join(";"));
    }
}
