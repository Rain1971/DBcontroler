//! Pruebas del TLS al conectar: la reserva sin cifrar del modo «preferido»
//! cuando el servidor solo ofrece un TLS que rustls rechaza, y la
//! clasificación de los fallos de conexión.
//!
//! Las de servidor están marcadas `#[ignore]` y necesitan instancias
//! privadas (`scripts/servidores-prueba.sh arrancar` y
//! `arrancar-tls-antiguo`):
//!
//! * `DBC_TEST_MYSQL_TLS_ANTIGUO`, `DBC_TEST_PG_TLS_ANTIGUO`: servidores que
//!   solo aceptan TLS 1.2 con el cifrado CBC AES256-SHA (el acuerdo con
//!   rustls falla con `HandshakeFailure`).
//! * `DBC_TEST_MYSQL`, `DBC_TEST_PG`: servidores con TLS moderno.

use dbcontroler_motor::controlador::{DestinoConexion, Sesion};
use dbcontroler_motor::ejecucion::{Control, Cupo, EventoEjecucion, Peticion};
use dbcontroler_motor::introspeccion::{Ambito, InfoServidor};
use dbcontroler_motor::perfil::{ModoTls, PerfilConexion};
use dbcontroler_motor::secretos::Secreto;
use dbcontroler_motor::{Error, Motor, Valor, motores};

fn perfil_de_url(url: &str, motor: Motor) -> (PerfilConexion, Option<Secreto>) {
    let (_, resto) = url.split_once("://").expect("URL sin esquema");
    let (credenciales, destino) = resto.rsplit_once('@').unwrap_or(("", resto));
    let (usuario, clave) = credenciales.split_once(':').unwrap_or((credenciales, ""));
    let (hostpuerto, base) = destino.split_once('/').unwrap_or((destino, ""));
    let (host, puerto) = hostpuerto.rsplit_once(':').map(|(h, p)| (h, p.parse().ok())).unwrap_or((hostpuerto, None));
    let mut p = PerfilConexion::nuevo("prueba", motor);
    p.host = host.into();
    p.puerto = puerto;
    p.usuario = usuario.into();
    p.base = base.into();
    (p, (!clave.is_empty()).then(|| Secreto::new(clave)))
}

fn servidor(variable: &str, motor: Motor) -> Option<(PerfilConexion, Option<Secreto>)> {
    match std::env::var(variable).ok().filter(|v| !v.is_empty()) {
        Some(u) => Some(perfil_de_url(&u, motor)),
        None => {
            eprintln!("{variable} no está definida: prueba omitida");
            None
        }
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap()
}

async fn conectar(p: &PerfilConexion, clave: &Option<Secreto>) -> Result<Box<dyn Sesion>, Error> {
    dbcontroler_motor::iniciar();
    motores::controlador(p.motor).conectar(&DestinoConexion::directo(p.clone(), clave.clone())).await
}

async fn probar(p: &PerfilConexion, clave: &Option<Secreto>) -> Result<InfoServidor, Error> {
    dbcontroler_motor::iniciar();
    motores::controlador(p.motor).probar(&DestinoConexion::directo(p.clone(), clave.clone())).await
}

fn con_modo(p: &PerfilConexion, modo: ModoTls) -> PerfilConexion {
    let mut p = p.clone();
    p.tls.modo = modo;
    p
}

/// Primera columna de la primera fila de una consulta.
async fn uno(s: &mut dyn Sesion, sql: &str) -> Valor {
    let (tx, rx) = async_channel::bounded(1024);
    s.ejecutar(&Peticion::new(sql), &tx, &Control::new(Cupo::ilimitado())).await.expect("ejecutar");
    drop(tx);
    while let Ok(e) = rx.recv().await {
        if let EventoEjecucion::Filas { filas, .. } = e
            && let Some(v) = filas.into_iter().next().and_then(|f| f.into_iter().next())
        {
            return v;
        }
    }
    panic!("sin filas: {sql}");
}

fn numero(v: Valor) -> i64 {
    match v {
        Valor::Entero(n) => n,
        Valor::Texto(t) => t.trim().parse().expect("número"),
        otro => panic!("no es un número: {otro:?}"),
    }
}

/// El error es el de negociación, con el mensaje nuevo.
fn es_negociacion(r: Result<impl Sized, Error>) {
    match r {
        Err(e @ Error::NegociacionTls { .. }) => {
            let m = e.explicacion().expect("explicación");
            assert!(m.starts_with("El servidor ha respondido, pero no se ha podido acordar el cifrado"), "{m}");
            assert!(m.contains("TLS 1.0 o 1.1"), "{m}");
            assert!(m.contains("Detalle técnico: received fatal alert: HandshakeFailure"), "{m}");
            assert!(!m.contains("llegar al servidor"), "{m}");
        }
        Err(e) => panic!("se esperaba un fallo de negociación TLS y llegó: {e:?}"),
        Ok(_) => panic!("se esperaba un fallo de negociación TLS y conectó"),
    }
}

// ─────────────── Servidor con TLS antiguo ───────────────

fn preferido_sin_cifrar(variable: &str, motor: Motor) {
    let Some((p, clave)) = servidor(variable, motor) else { return };
    runtime().block_on(async {
        let p = con_modo(&p, ModoTls::Preferido);
        let mut s = conectar(&p, &clave).await.expect("«preferido» debe conectar sin cifrar");
        let info = s.info().await.unwrap();
        assert_eq!(info.cifrada, Some(false), "debe ir sin cifrar");
        assert!(info.cifrado_antiguo, "la sesión debe quedar marcada");
        assert_eq!(numero(uno(s.as_mut(), "SELECT 41 + 1").await), 42);
        // Las reconexiones internas de la sesión conservan la marca.
        if motor == Motor::Postgres {
            s.usar(&Ambito::Base("postgres".into())).await.unwrap();
            let info = s.info().await.unwrap();
            assert_eq!(info.base_actual.as_deref(), Some("postgres"));
            assert!(info.cifrado_antiguo);
            assert_eq!(info.cifrada, Some(false));
        }
        s.cerrar().await.unwrap();
        // «Probar conexión» lo informa igual.
        let info = probar(&p, &clave).await.unwrap();
        assert!(info.cifrado_antiguo);
    });
}

fn exigentes_fallan(variable: &str, motor: Motor) {
    let Some((p, clave)) = servidor(variable, motor) else { return };
    runtime().block_on(async {
        for modo in [ModoTls::Requerido, ModoTls::VerificarCa, ModoTls::VerificarTodo] {
            es_negociacion(conectar(&con_modo(&p, modo), &clave).await);
        }
        // Sin cifrar conecta, y sin marca de cifrado antiguo.
        let mut s = conectar(&con_modo(&p, ModoTls::Desactivado), &clave).await.unwrap();
        let info = s.info().await.unwrap();
        assert_eq!(info.cifrada, Some(false));
        assert!(!info.cifrado_antiguo);
        s.cerrar().await.unwrap();
    });
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL_TLS_ANTIGUO"]
fn mysql_tls_antiguo_preferido_conecta_sin_cifrar() {
    preferido_sin_cifrar("DBC_TEST_MYSQL_TLS_ANTIGUO", Motor::MariaDb);
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL_TLS_ANTIGUO"]
fn mysql_tls_antiguo_requerido_falla_con_mensaje_claro() {
    exigentes_fallan("DBC_TEST_MYSQL_TLS_ANTIGUO", Motor::MariaDb);
}

#[test]
#[ignore = "necesita DBC_TEST_PG_TLS_ANTIGUO"]
fn postgres_tls_antiguo_preferido_conecta_sin_cifrar() {
    preferido_sin_cifrar("DBC_TEST_PG_TLS_ANTIGUO", Motor::Postgres);
}

#[test]
#[ignore = "necesita DBC_TEST_PG_TLS_ANTIGUO"]
fn postgres_tls_antiguo_requerido_falla_con_mensaje_claro() {
    exigentes_fallan("DBC_TEST_PG_TLS_ANTIGUO", Motor::Postgres);
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL_TLS_ANTIGUO y DBC_TEST_PG_TLS_ANTIGUO"]
fn tls_antiguo_con_contrasena_erronea() {
    // En «preferido» el acuerdo TLS falla antes de la contraseña: se
    // reintenta sin cifrar y entonces es el servidor el que la rechaza. En
    // «requerido» no hay reintento: el error es el de TLS.
    for (variable, motor) in [("DBC_TEST_MYSQL_TLS_ANTIGUO", Motor::MariaDb), ("DBC_TEST_PG_TLS_ANTIGUO", Motor::Postgres)] {
        let Some((p, _)) = servidor(variable, motor) else { continue };
        let mala = Some(Secreto::new("no-es-la-clave"));
        runtime().block_on(async {
            let r = conectar(&con_modo(&p, ModoTls::Preferido), &mala).await;
            assert!(matches!(r, Err(Error::Autenticacion(_))), "{motor:?}: {:?}", r.err());
            es_negociacion(conectar(&con_modo(&p, ModoTls::Requerido), &mala).await);
        });
    }
}

// ─────────────── Servidor con TLS moderno ───────────────

fn moderno_cifra(variable: &str, motor: Motor) {
    let Some((p, clave)) = servidor(variable, motor) else { return };
    runtime().block_on(async {
        for modo in [ModoTls::Preferido, ModoTls::Requerido] {
            let mut s = conectar(&con_modo(&p, modo), &clave).await.expect("conectar");
            let info = s.info().await.unwrap();
            assert_eq!(info.cifrada, Some(true), "{motor:?} {modo:?}: debe ir cifrada");
            assert!(!info.cifrado_antiguo);
            s.cerrar().await.unwrap();
        }
    });
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL con TLS"]
fn mysql_tls_moderno_cifra() {
    moderno_cifra("DBC_TEST_MYSQL", Motor::MariaDb);
}

#[test]
#[ignore = "necesita DBC_TEST_PG con TLS"]
fn postgres_tls_moderno_cifra() {
    moderno_cifra("DBC_TEST_PG", Motor::Postgres);
}

// ─────────────── Intentos de conexión ───────────────

/// Intermediario TCP en 127.0.0.1 que cuenta las conexiones que recibe y
/// las reenvía al servidor. Así se ve cuántos intentos hace el cliente sin
/// depender de los contadores del servidor, que comparten las demás pruebas.
struct Contador {
    perfil: PerfilConexion,
    conexiones: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Contador {
    async fn delante_de(p: &PerfilConexion) -> Contador {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let destino = format!("{}:{}", p.host, p.puerto.expect("puerto"));
        let escucha = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut perfil = p.clone();
        perfil.host = "127.0.0.1".into();
        perfil.puerto = Some(escucha.local_addr().unwrap().port());
        let conexiones = std::sync::Arc::new(AtomicUsize::new(0));
        let cuenta = conexiones.clone();
        tokio::spawn(async move {
            while let Ok((mut entrada, _)) = escucha.accept().await {
                cuenta.fetch_add(1, Ordering::SeqCst);
                let destino = destino.clone();
                tokio::spawn(async move {
                    if let Ok(mut salida) = tokio::net::TcpStream::connect(destino).await {
                        let _ = tokio::io::copy_bidirectional(&mut entrada, &mut salida).await;
                    }
                });
            }
        });
        Contador { perfil, conexiones }
    }

    /// Conexiones recibidas desde la última llamada.
    fn tomar(&self) -> usize {
        self.conexiones.swap(0, std::sync::atomic::Ordering::SeqCst)
    }
}

/// Contraseña errónea reconocible: no debe aparecer en ningún error.
const CLAVE_MALA: &str = "Clave-Que-No-Debe-Salir-7319";

fn sin_clave(e: &Error) {
    for texto in [e.to_string(), format!("{e:?}"), e.explicacion().unwrap_or_default()] {
        assert!(!texto.contains(CLAVE_MALA), "la contraseña aparece en el error: {texto}");
    }
}

/// Servidor con TLS moderno: ni la contraseña errónea ni una base que no
/// existe provocan un segundo intento, en ningún modo.
fn moderno_un_solo_intento(variable: &str, motor: Motor) {
    let Some((p, clave)) = servidor(variable, motor) else { return };
    runtime().block_on(async {
        let c = Contador::delante_de(&p).await;
        for modo in [ModoTls::Preferido, ModoTls::Requerido] {
            let p = con_modo(&c.perfil, modo);
            let r = conectar(&p, &Some(Secreto::new(CLAVE_MALA))).await;
            let e = r.err().expect("con la contraseña errónea no debe conectar");
            assert!(matches!(e, Error::Autenticacion(_)), "{motor:?} {modo:?}: {e:?}");
            sin_clave(&e);
            assert_eq!(c.tomar(), 1, "{motor:?} {modo:?}: contraseña errónea, un solo intento");

            let mut sin_base = p.clone();
            sin_base.base = "base_que_no_existe".into();
            let e = conectar(&sin_base, &clave).await.err().expect("con una base inexistente no debe conectar");
            assert!(matches!(e, Error::Servidor(_)), "{motor:?} {modo:?}: {e:?}");
            assert_eq!(c.tomar(), 1, "{motor:?} {modo:?}: base inexistente, un solo intento");
        }
    });
}

/// Servidor con TLS antiguo: los modos que exigen cifrado lo intentan una
/// sola vez y nunca sin TLS; «preferido» repite una vez sin cifrar.
fn antiguo_intentos(variable: &str, motor: Motor) {
    let Some((p, clave)) = servidor(variable, motor) else { return };
    runtime().block_on(async {
        let c = Contador::delante_de(&p).await;
        for modo in [ModoTls::Requerido, ModoTls::VerificarCa, ModoTls::VerificarTodo] {
            for secreto in [clave.clone(), Some(Secreto::new(CLAVE_MALA))] {
                let r = conectar(&con_modo(&c.perfil, modo), &secreto).await;
                if let Err(e) = &r {
                    sin_clave(e);
                }
                es_negociacion(r);
                assert_eq!(c.tomar(), 1, "{motor:?} {modo:?}: un solo intento, sin reserva");
            }
        }
        let mut s = conectar(&con_modo(&c.perfil, ModoTls::Preferido), &clave).await.expect("«preferido» debe conectar");
        assert!(s.info().await.unwrap().cifrado_antiguo);
        s.cerrar().await.unwrap();
        assert_eq!(c.tomar(), 2, "{motor:?}: «preferido», el intento con TLS y uno sin cifrar");

        let e = conectar(&con_modo(&c.perfil, ModoTls::Preferido), &Some(Secreto::new(CLAVE_MALA))).await.err().expect("no debe conectar");
        assert!(matches!(e, Error::Autenticacion(_)), "{motor:?}: {e:?}");
        sin_clave(&e);
        assert_eq!(c.tomar(), 2, "{motor:?}: el reintento sin cifrar es uno solo");
    });
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL"]
fn mysql_moderno_sin_reintentos() {
    moderno_un_solo_intento("DBC_TEST_MYSQL", Motor::MariaDb);
}

#[test]
#[ignore = "necesita DBC_TEST_PG"]
fn postgres_moderno_sin_reintentos() {
    moderno_un_solo_intento("DBC_TEST_PG", Motor::Postgres);
}

#[test]
#[ignore = "necesita DBC_TEST_MYSQL_TLS_ANTIGUO"]
fn mysql_tls_antiguo_intentos() {
    antiguo_intentos("DBC_TEST_MYSQL_TLS_ANTIGUO", Motor::MariaDb);
}

#[test]
#[ignore = "necesita DBC_TEST_PG_TLS_ANTIGUO"]
fn postgres_tls_antiguo_intentos() {
    antiguo_intentos("DBC_TEST_PG_TLS_ANTIGUO", Motor::Postgres);
}

// ─────────────── Sin servidor ───────────────

#[test]
fn puerto_cerrado_es_inalcanzable() {
    // Un puerto alto que se acaba de liberar: la conexión se rechaza.
    let puerto = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    runtime().block_on(async {
        for motor in [Motor::MariaDb, Motor::Postgres, Motor::SqlServer] {
            let mut p = PerfilConexion::nuevo("cerrado", motor);
            p.host = "127.0.0.1".into();
            p.puerto = Some(puerto);
            p.usuario = "prueba".into();
            p.espera_conexion_s = 5;
            let r = conectar(&p, &Some(Secreto::new("x"))).await;
            assert!(matches!(r, Err(Error::Inalcanzable(_))), "{motor:?}: {:?}", r.err());
        }
    });
}
