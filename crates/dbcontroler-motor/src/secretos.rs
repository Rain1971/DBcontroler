//! Contraseñas en el llavero del sistema (Secret Service: GNOME Keyring,
//! KWallet, KeePassXC…), nunca en archivos.
//!
//! Cada secreto se guarda con los atributos
//! `aplicacion=dbcontroler`, `conexion=<uuid>`, `tipo=<base|ssh|frase_ssh>`
//! y la etiqueta «DBcontroler: <nombre del perfil> (<tipo>)».

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::{Error, Result};

/// Texto secreto: se borra de la memoria al soltarlo y no se muestra en
/// `Debug`.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Secreto(String);

impl Secreto {
    pub fn new(s: impl Into<String>) -> Self {
        Secreto(s.into())
    }

    /// Acceso al texto (solo para pasarlo al controlador).
    pub fn exponer(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for Secreto {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for Secreto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secreto(***)")
    }
}

/// Qué secreto de un perfil.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TipoSecreto {
    /// Contraseña de la base de datos.
    Base,
    /// Contraseña SSH.
    Ssh,
    /// Frase de la clave privada SSH.
    FraseSsh,
}

impl TipoSecreto {
    pub fn atributo(self) -> &'static str {
        match self {
            TipoSecreto::Base => "base",
            TipoSecreto::Ssh => "ssh",
            TipoSecreto::FraseSsh => "frase_ssh",
        }
    }
}

/// Clave de un secreto en el llavero.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClaveSecreto {
    pub conexion: Uuid,
    pub tipo: TipoSecreto,
}

/// Secretos de un perfil al guardarlo desde el formulario. `None` = no
/// tocar el que haya; `Some(vacío)` = borrarlo.
#[derive(Debug, Clone, Default)]
pub struct SecretosPerfil {
    pub base: Option<Secreto>,
    pub ssh: Option<Secreto>,
    pub frase_ssh: Option<Secreto>,
}

/// Llavero.
#[async_trait]
pub trait Llavero: Send + Sync {
    /// Guarda (o reemplaza) un secreto. `etiqueta` es lo que verá el
    /// usuario en su gestor de contraseñas.
    async fn guardar(&self, clave: &ClaveSecreto, etiqueta: &str, secreto: &Secreto) -> Result<()>;
    /// Lee un secreto (`None` si no existe). Puede hacer que el sistema
    /// pida desbloquear el llavero.
    async fn leer(&self, clave: &ClaveSecreto) -> Result<Option<Secreto>>;
    async fn borrar(&self, clave: &ClaveSecreto) -> Result<()>;
    /// Borra todos los secretos de un perfil.
    async fn borrar_perfil(&self, conexion: Uuid) -> Result<()> {
        for tipo in [TipoSecreto::Base, TipoSecreto::Ssh, TipoSecreto::FraseSsh] {
            self.borrar(&ClaveSecreto { conexion, tipo }).await?;
        }
        Ok(())
    }
    /// ¿Está disponible? (Sin Secret Service, la interfaz avisa y ofrece
    /// «Preguntar siempre».)
    async fn disponible(&self) -> bool;
}

/// Llavero del sistema por D-Bus (crate `secret-service`, cifrado de la
/// sesión con primitivas en Rust).
#[derive(Debug, Default)]
pub struct LlaveroSistema;

impl LlaveroSistema {
    async fn servicio() -> Result<secret_service::SecretService<'static>> {
        secret_service::SecretService::connect(secret_service::EncryptionType::Dh)
            .await
            .map_err(|e| Error::Llavero(format!("no hay servicio de llavero (Secret Service): {e}")))
    }

    fn atributos(clave: &ClaveSecreto) -> (String, &'static str) {
        (clave.conexion.to_string(), clave.tipo.atributo())
    }
}

fn error_llavero(e: secret_service::Error) -> Error {
    Error::Llavero(e.to_string())
}

#[async_trait]
impl Llavero for LlaveroSistema {
    async fn guardar(&self, clave: &ClaveSecreto, etiqueta: &str, secreto: &Secreto) -> Result<()> {
        let ss = Self::servicio().await?;
        let coleccion = ss.get_default_collection().await.map_err(error_llavero)?;
        coleccion.ensure_unlocked().await.map_err(error_llavero)?;
        let (conexion, tipo) = Self::atributos(clave);
        let atributos = HashMap::from([(APLICACION.0, APLICACION.1), ("conexion", conexion.as_str()), ("tipo", tipo)]);
        coleccion
            .create_item(etiqueta, atributos, secreto.exponer().as_bytes(), true, "text/plain")
            .await
            .map_err(error_llavero)?;
        Ok(())
    }

    async fn leer(&self, clave: &ClaveSecreto) -> Result<Option<Secreto>> {
        let ss = Self::servicio().await?;
        let (conexion, tipo) = Self::atributos(clave);
        let atributos = HashMap::from([(APLICACION.0, APLICACION.1), ("conexion", conexion.as_str()), ("tipo", tipo)]);
        let r = ss.search_items(atributos).await.map_err(error_llavero)?;
        let Some(item) = r.unlocked.first().or(r.locked.first()) else { return Ok(None) };
        item.ensure_unlocked().await.map_err(error_llavero)?;
        let mut bytes = item.get_secret().await.map_err(error_llavero)?;
        let texto = String::from_utf8(bytes.clone()).map_err(|_| Error::Llavero("el secreto guardado no es texto".into()));
        bytes.zeroize();
        Ok(Some(Secreto::new(texto?)))
    }

    async fn borrar(&self, clave: &ClaveSecreto) -> Result<()> {
        let ss = Self::servicio().await?;
        let (conexion, tipo) = Self::atributos(clave);
        let atributos = HashMap::from([(APLICACION.0, APLICACION.1), ("conexion", conexion.as_str()), ("tipo", tipo)]);
        let r = ss.search_items(atributos).await.map_err(error_llavero)?;
        for item in r.unlocked.iter().chain(r.locked.iter()) {
            item.delete().await.map_err(error_llavero)?;
        }
        Ok(())
    }

    async fn disponible(&self) -> bool {
        match Self::servicio().await {
            Ok(ss) => ss.get_default_collection().await.is_ok(),
            Err(_) => false,
        }
    }
}

/// Atributo común de todos los secretos de DBcontroler.
const APLICACION: (&str, &str) = ("aplicacion", "dbcontroler");

/// Etiqueta que verá el usuario en su gestor de contraseñas.
pub fn etiqueta(nombre_perfil: &str, tipo: TipoSecreto) -> String {
    let que = match tipo {
        TipoSecreto::Base => "contraseña",
        TipoSecreto::Ssh => "contraseña SSH",
        TipoSecreto::FraseSsh => "frase de la clave SSH",
    };
    format!("DBcontroler: {nombre_perfil} ({que})")
}

/// Llavero en memoria (pruebas, modo aislado y capturas).
#[derive(Debug, Default)]
pub struct LlaveroMemoria {
    datos: Mutex<HashMap<ClaveSecreto, Secreto>>,
}

impl LlaveroMemoria {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl Llavero for LlaveroMemoria {
    async fn guardar(&self, clave: &ClaveSecreto, _etiqueta: &str, secreto: &Secreto) -> Result<()> {
        self.datos.lock().unwrap_or_else(|e| e.into_inner()).insert(clave.clone(), secreto.clone());
        Ok(())
    }
    async fn leer(&self, clave: &ClaveSecreto) -> Result<Option<Secreto>> {
        Ok(self.datos.lock().unwrap_or_else(|e| e.into_inner()).get(clave).cloned())
    }
    async fn borrar(&self, clave: &ClaveSecreto) -> Result<()> {
        self.datos.lock().unwrap_or_else(|e| e.into_inner()).remove(clave);
        Ok(())
    }
    async fn disponible(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_secreto_no_se_ve() {
        assert_eq!(format!("{:?}", Secreto::new("clave")), "Secreto(***)");
    }

    #[test]
    fn llavero_en_memoria() {
        futures::executor::block_on(async {
            let l = LlaveroMemoria::new();
            let id = Uuid::new_v4();
            let c = ClaveSecreto { conexion: id, tipo: TipoSecreto::Base };
            l.guardar(&c, "prueba", &Secreto::new("s3")).await.unwrap();
            assert_eq!(l.leer(&c).await.unwrap().unwrap().exponer(), "s3");
            l.borrar_perfil(id).await.unwrap();
            assert!(l.leer(&c).await.unwrap().is_none());
        });
    }
}
