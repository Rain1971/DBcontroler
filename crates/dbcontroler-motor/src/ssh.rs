//! Túnel SSH (russh): escucha en `127.0.0.1:<puerto libre>` y reenvía
//! cada conexión entrante por un canal `direct-tcpip` al servidor de base
//! de datos tal como se ve desde el servidor SSH.
//!
//! Las huellas aceptadas se guardan en `~/.config/dbcontroler/hosts_conocidos`
//! (formato de OpenSSH) y también se consulta `~/.ssh/known_hosts`. Una
//! huella desconocida se pregunta al usuario; una huella distinta de la
//! guardada se rechaza siempre con un aviso de posible suplantación.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use russh::keys::PublicKey;

use crate::perfil::{AutenticacionSsh, OpcionesSsh};
use crate::secretos::Secreto;
use crate::{Error, Result};

/// Respuestas que el túnel necesita del usuario. La fachada las convierte
/// en [`crate::fachada::Pregunta`] para la interfaz.
#[async_trait]
pub trait InteraccionSsh: Send + Sync {
    /// Host desconocido: ¿se acepta y se guarda la huella (SHA256 en
    /// base64, como OpenSSH)?
    async fn aceptar_host(&self, host: &str, puerto: u16, algoritmo: &str, huella: &str) -> bool;
    /// Contraseña o frase que no está en el llavero. `None` = cancelar.
    async fn pedir_secreto(&self, mensaje: &str) -> Option<Secreto>;
}

/// Lo necesario para abrir un túnel.
pub struct ParametrosTunel {
    pub ssh: OpcionesSsh,
    /// Contraseña o frase (si ya se conoce).
    pub secreto: Option<Secreto>,
    /// Destino visto desde el servidor SSH.
    pub destino_host: String,
    pub destino_puerto: u16,
    pub hosts_conocidos: PathBuf,
    pub interaccion: Arc<dyn InteraccionSsh>,
}

/// Túnel abierto. Se cierra al soltarlo.
pub struct Tunel {
    puerto_local: u16,
    parar: Option<tokio::sync::oneshot::Sender<()>>,
}

/// Resultado de buscar la huella de un servidor en un archivo
/// `known_hosts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EstadoHuella {
    Conocida,
    Desconocida,
    /// Hay otra clave del mismo tipo guardada para ese servidor (línea).
    Cambiada(usize),
}

/// Busca la clave de un servidor en un archivo `known_hosts`.
pub fn comprobar_huella(archivo: &Path, host: &str, puerto: u16, clave: &PublicKey) -> EstadoHuella {
    match russh::keys::check_known_hosts_path(host, puerto, clave, archivo) {
        Ok(true) => EstadoHuella::Conocida,
        Err(russh::keys::Error::KeyChanged { line }) => EstadoHuella::Cambiada(line),
        _ => EstadoHuella::Desconocida,
    }
}

/// Algoritmo de otra clave guardada para el mismo host y puerto (distinta
/// de `clave`), si la hay.
pub fn otra_clave_guardada(archivo: &Path, host: &str, puerto: u16, clave: &PublicKey) -> Option<String> {
    let guardadas = russh::keys::known_hosts::known_host_keys_path(host, puerto, archivo).ok()?;
    guardadas.into_iter().find(|(_, k)| k.key_data() != clave.key_data()).map(|(_, k)| k.algorithm().to_string())
}

/// Huella SHA256 en base64, como la escribe OpenSSH (`SHA256:…`).
pub fn huella(clave: &PublicKey) -> String {
    clave.fingerprint(russh::keys::HashAlg::Sha256).to_string()
}

/// Manejador de la conexión SSH: comprueba la clave del servidor.
struct Manejador {
    host: String,
    puerto: u16,
    hosts_conocidos: PathBuf,
    interaccion: Arc<dyn InteraccionSsh>,
    rechazo: Arc<Mutex<Option<String>>>,
}

impl Manejador {
    fn rechazar(&self, motivo: String) {
        *self.rechazo.lock().unwrap_or_else(|e| e.into_inner()) = Some(motivo);
    }
}

impl russh::client::Handler for Manejador {
    type Error = russh::Error;

    async fn check_server_key(&mut self, clave: &russh::keys::PublicKeyOrCertificate) -> std::result::Result<bool, Self::Error> {
        let clave = match clave {
            russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            russh::keys::PublicKeyOrCertificate::Certificate(c) => PublicKey::new(c.public_key().clone(), ""),
        };
        let propias = self.hosts_conocidos.clone();
        let del_usuario = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".ssh/known_hosts"));
        for archivo in std::iter::once(propias).chain(del_usuario) {
            match comprobar_huella(&archivo, &self.host, self.puerto, &clave) {
                EstadoHuella::Conocida => return Ok(true),
                EstadoHuella::Cambiada(linea) => {
                    self.rechazar(format!(
                        "la clave del servidor {} ha cambiado respecto a la guardada en {} (línea {linea}): puede ser una suplantación; \
                         no se conecta. Si el cambio es legítimo, borre esa línea.",
                        self.host,
                        archivo.display()
                    ));
                    return Ok(false);
                }
                EstadoHuella::Desconocida => {}
            }
        }
        // Una clave de otro algoritmo para el mismo host no es una primera
        // conexión: OpenSSH avisa igual de una posible suplantación.
        for archivo in std::iter::once(self.hosts_conocidos.clone())
            .chain(std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".ssh/known_hosts")))
        {
            if let Some(otra) = otra_clave_guardada(&archivo, &self.host, self.puerto, &clave) {
                self.rechazar(format!(
                    "el servidor {} presenta una clave {} pero en {} ya hay guardada una clave {otra} para él: puede ser una \
                     suplantación; no se conecta. Si el cambio es legítimo, borre la clave antigua de ese archivo.",
                    self.host,
                    clave.algorithm(),
                    archivo.display()
                ));
                return Ok(false);
            }
        }
        let algoritmo = clave.algorithm().to_string();
        if self.interaccion.aceptar_host(&self.host, self.puerto, &algoritmo, &huella(&clave)).await {
            if let Err(e) = russh::keys::known_hosts::learn_known_hosts_path(&self.host, self.puerto, &clave, &self.hosts_conocidos) {
                aviso(&format!("no se pudo guardar la huella: {e}"));
            }
            Ok(true)
        } else {
            self.rechazar(format!("no se ha aceptado la clave del servidor {}", self.host));
            Ok(false)
        }
    }
}

/// Avisos que no deben parar el túnel (se escriben en la salida de errores).
fn aviso(texto: &str) {
    eprintln!("dbcontroler: {texto}");
}

/// Ruta con `~` expandida.
fn expandir(ruta: &Path) -> PathBuf {
    match ruta.strip_prefix("~") {
        Ok(resto) => std::env::var_os("HOME").map(|h| PathBuf::from(h).join(resto)).unwrap_or_else(|| ruta.to_path_buf()),
        Err(_) => ruta.to_path_buf(),
    }
}

fn error_ssh(e: impl std::fmt::Display) -> Error {
    Error::Ssh(e.to_string())
}

impl Tunel {
    /// Conecta, autentica y empieza a escuchar. Debe llamarse dentro del
    /// runtime de tokio.
    pub async fn abrir(p: ParametrosTunel) -> Result<Tunel> {
        use russh::client;
        let ssh = &p.ssh;
        let rechazo = Arc::new(Mutex::new(None));
        let manejador = Manejador {
            host: ssh.host.clone(),
            puerto: ssh.puerto,
            hosts_conocidos: p.hosts_conocidos.clone(),
            interaccion: p.interaccion.clone(),
            rechazo: rechazo.clone(),
        };
        let config = Arc::new(client::Config {
            nodelay: true,
            inactivity_timeout: None,
            keepalive_interval: (ssh.mantener_vivo_s > 0).then(|| Duration::from_secs(ssh.mantener_vivo_s.into())),
            ..Default::default()
        });
        let conexion = tokio::time::timeout(Duration::from_secs(30), client::connect(config, (ssh.host.as_str(), ssh.puerto), manejador))
            .await
            .map_err(|_| Error::Ssh(format!("{}:{} no responde", ssh.host, ssh.puerto)))?;
        let mut sesion = match conexion {
            Ok(s) => s,
            Err(e) => {
                let motivo = rechazo.lock().unwrap_or_else(|e| e.into_inner()).take();
                return Err(Error::Ssh(motivo.unwrap_or_else(|| e.to_string())));
            }
        };
        let autenticado = match ssh.autenticacion {
            AutenticacionSsh::Agente => {
                let mut agente = russh::keys::agent::client::AgentClient::connect_env()
                    .await
                    .map_err(|e| Error::Ssh(format!("no se encuentra el agente SSH (SSH_AUTH_SOCK): {e}")))?;
                let identidades = agente.request_identities().await.map_err(error_ssh)?;
                let mut ok = false;
                for id in identidades {
                    let clave = id.public_key().into_owned();
                    let hash = if clave.algorithm().is_rsa() { sesion.best_supported_rsa_hash().await.map_err(error_ssh)?.flatten() } else { None };
                    if let Ok(r) = sesion.authenticate_publickey_with(&ssh.usuario, clave, hash, &mut agente).await
                        && r.success()
                    {
                        ok = true;
                        break;
                    }
                }
                ok
            }
            AutenticacionSsh::Clave => {
                let ruta = expandir(ssh.clave_privada.as_deref().unwrap_or(Path::new("~/.ssh/id_ed25519")));
                let clave = match russh::keys::load_secret_key(&ruta, p.secreto.as_ref().map(Secreto::exponer)) {
                    Ok(k) => k,
                    Err(russh::keys::Error::KeyIsEncrypted) => {
                        let frase = p
                            .interaccion
                            .pedir_secreto(&format!("Frase de la clave SSH {}", ruta.display()))
                            .await
                            .ok_or(Error::Cancelado)?;
                        russh::keys::load_secret_key(&ruta, Some(frase.exponer())).map_err(|e| Error::Ssh(format!("{}: {e}", ruta.display())))?
                    }
                    Err(e) => return Err(Error::Ssh(format!("{}: {e}", ruta.display()))),
                };
                let hash = sesion.best_supported_rsa_hash().await.map_err(error_ssh)?.flatten();
                sesion
                    .authenticate_publickey(&ssh.usuario, russh::keys::PrivateKeyWithHashAlg::new(Arc::new(clave), hash))
                    .await
                    .map_err(error_ssh)?
                    .success()
            }
            AutenticacionSsh::Contrasena => {
                let secreto = match &p.secreto {
                    Some(s) => s.clone(),
                    None => p
                        .interaccion
                        .pedir_secreto(&format!("Contraseña SSH de {}@{}", ssh.usuario, ssh.host))
                        .await
                        .ok_or(Error::Cancelado)?,
                };
                sesion.authenticate_password(&ssh.usuario, secreto.exponer()).await.map_err(error_ssh)?.success()
            }
        };
        if !autenticado {
            return Err(Error::Ssh(format!("el servidor SSH {} no ha aceptado la autenticación de «{}»", ssh.host, ssh.usuario)));
        }
        let escucha = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let puerto_local = escucha.local_addr()?.port();
        let (parar, mut parada) = tokio::sync::oneshot::channel::<()>();
        let sesion = Arc::new(sesion);
        let (destino_host, destino_puerto) = (p.destino_host.clone(), p.destino_puerto);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut parada => break,
                    aceptada = escucha.accept() => {
                        let Ok((mut socket, origen)) = aceptada else { break };
                        let _ = socket.set_nodelay(true);
                        let s = sesion.clone();
                        let h = destino_host.clone();
                        tokio::spawn(async move {
                            match s.channel_open_direct_tcpip(h, u32::from(destino_puerto), origen.ip().to_string(), u32::from(origen.port())).await {
                                Ok(canal) => {
                                    let mut flujo = canal.into_stream();
                                    let _ = tokio::io::copy_bidirectional(&mut socket, &mut flujo).await;
                                }
                                Err(e) => aviso(&format!("el túnel SSH no pudo abrir el canal: {e}")),
                            }
                        });
                    }
                }
            }
            let _ = sesion.disconnect(russh::Disconnect::ByApplication, "", "es").await;
        });
        Ok(Tunel { puerto_local, parar: Some(parar) })
    }

    /// Puerto local al que debe conectarse el controlador.
    pub fn puerto_local(&self) -> u16 {
        self.puerto_local
    }

    /// Cierra el túnel y las conexiones reenviadas.
    pub fn cerrar(mut self) {
        if let Some(p) = self.parar.take() {
            let _ = p.send(());
        }
    }
}

impl Drop for Tunel {
    fn drop(&mut self) {
        if let Some(p) = self.parar.take() {
            let _ = p.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Claves públicas de prueba (sin comentario, como las manda un servidor).
    const CLAVE_A: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGfjJITnHcwGms+4HStdzKWZEXZLnb/z3187STyKH5KU";
    const CLAVE_B: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKjurwVIzUTv99ZV9o+6kzJyYcdbPKHcqdbgYPD87U7n";
    const CLAVE_RSA: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQDI4VxvQptCrqlwjs1EZk4sUiAzf3vphNiWqDaJgSvzXbm1KbW/ys1AHWZEnieYgYLsWSLzxJIRfVRUxgd2+Bzb6MLPerX82rH74boYfRj/E0+j0b7LXQ+ZBaKhQVHxjrIMPLiDulN9tVUrzu5ph68k8oBRXfMUuRnY3x/8pELgsQ== prueba";

    #[test]
    fn huellas_conocidas_y_cambiadas() {
        let d = tempfile::tempdir().unwrap();
        let archivo = d.path().join("hosts_conocidos");
        let a = PublicKey::from_openssh(CLAVE_A).unwrap();
        let b = PublicKey::from_openssh(CLAVE_B).unwrap();
        assert_eq!(comprobar_huella(&archivo, "bastion.ejemplo.org", 22, &a), EstadoHuella::Desconocida);
        russh::keys::known_hosts::learn_known_hosts_path("bastion.ejemplo.org", 2222, &a, &archivo).unwrap();
        assert_eq!(comprobar_huella(&archivo, "bastion.ejemplo.org", 2222, &a), EstadoHuella::Conocida);
        // Mismo servidor, otra clave del mismo tipo: posible suplantación.
        assert!(matches!(comprobar_huella(&archivo, "bastion.ejemplo.org", 2222, &b), EstadoHuella::Cambiada(_)));
        // Otro puerto: es otro servidor.
        assert_eq!(comprobar_huella(&archivo, "bastion.ejemplo.org", 22, &b), EstadoHuella::Desconocida);
        assert!(huella(&a).starts_with("SHA256:"));
        assert_ne!(huella(&a), huella(&b));
        assert_eq!(expandir(Path::new("/x/y")), Path::new("/x/y"));
        // Clave de otro algoritmo para un host conocido: russh la da por
        // desconocida, pero no es una primera conexión.
        let rsa = PublicKey::from_openssh(CLAVE_RSA).unwrap();
        assert_eq!(comprobar_huella(&archivo, "bastion.ejemplo.org", 2222, &rsa), EstadoHuella::Desconocida);
        assert_eq!(otra_clave_guardada(&archivo, "bastion.ejemplo.org", 2222, &rsa).as_deref(), Some("ssh-ed25519"));
        assert_eq!(otra_clave_guardada(&archivo, "bastion.ejemplo.org", 2222, &a), None);
        assert_eq!(otra_clave_guardada(&archivo, "otro.ejemplo.org", 22, &rsa), None);
    }
}
