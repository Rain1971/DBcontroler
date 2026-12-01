//! Un millón de filas en streaming con SQLite sin cargarlas en memoria.
//!
//! Va en un binario de pruebas propio para que la medida de memoria (pico
//! de memoria residente del proceso, `VmHWM`) no se mezcle con otras
//! pruebas.

use dbcontroler_motor::controlador::DestinoConexion;
use dbcontroler_motor::ejecucion::{Control, Cupo, EventoEjecucion, Peticion};
use dbcontroler_motor::perfil::PerfilConexion;
use dbcontroler_motor::{Motor, Valor, motores};

/// Pico de memoria residente del proceso en KiB (Linux).
fn pico_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmHWM:")).and_then(|l| l.split_whitespace().nth(1)?.parse().ok()))
        .unwrap_or(0)
}

#[test]
fn sqlite_un_millon_de_filas() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    rt.block_on(async {
        dbcontroler_motor::iniciar();
        let mut p = PerfilConexion::nuevo("streaming", Motor::Sqlite);
        p.archivo = Some(":memory:".into());
        let mut s = motores::controlador(Motor::Sqlite).conectar(&DestinoConexion::directo(p, None)).await.unwrap();
        let n: usize = 1_000_000;
        // Cada fila lleva un texto de 100 caracteres: el millón entero en
        // memoria ocuparía más de 250 MB.
        let sql = format!(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < {n}) \
             SELECT x, x * 0.5, printf('%0100d', x), x % 7 = 0 FROM n"
        );
        let antes = pico_kib();
        let (tx, rx) = async_channel::bounded(4);
        let consumidor = tokio::spawn(async move {
            let (mut filas, mut ultimo) = (0usize, None);
            while let Ok(e) = rx.recv().await {
                if let EventoEjecucion::Filas { filas: f, .. } = e {
                    filas += f.len();
                    ultimo = f.last().map(|x| x[0].clone());
                }
            }
            (filas, ultimo)
        });
        let r = s.ejecutar(&Peticion::new(sql), &tx, &Control::new(Cupo::ilimitado())).await.unwrap();
        drop(tx);
        let (filas, ultimo) = consumidor.await.unwrap();
        let crecimiento_mib = (pico_kib().saturating_sub(antes)) / 1024;
        assert!(r.sentencias[0].error.is_none(), "{:?}", r.sentencias[0].error);
        assert_eq!(filas, n);
        assert_eq!(ultimo, Some(Valor::Entero(n as i64)));
        assert_eq!(r.sentencias[0].devueltas, n as u64);
        eprintln!("crecimiento del pico de memoria: {crecimiento_mib} MiB");
        assert!(crecimiento_mib < 64, "la memoria creció {crecimiento_mib} MiB: las filas no van en streaming");
        s.cerrar().await.unwrap();
    });
}
