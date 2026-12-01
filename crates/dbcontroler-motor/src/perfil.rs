//! Perfiles de conexión (`~/.config/dbcontroler/conexiones.toml`).
//!
//! El archivo nunca lleva contraseñas: van al llavero ([`crate::secretos`])
//! con el `id` del perfil. Se escribe de forma atómica con permisos 600.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::valor::Motor;
use crate::{Error, Result};

/// Versión del formato de `conexiones.toml`.
pub const VERSION_FORMATO: u32 = 1;

/// Entorno de una conexión: decide el color de la barra, el aviso
/// permanente y las confirmaciones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Entorno {
    #[default]
    Desarrollo,
    Pruebas,
    Produccion,
    /// Sin etiqueta (no se colorea).
    Ninguno,
}

impl Entorno {
    pub fn nombre(self) -> &'static str {
        match self {
            Entorno::Desarrollo => "Desarrollo",
            Entorno::Pruebas => "Pruebas",
            Entorno::Produccion => "Producción",
            Entorno::Ninguno => "Sin entorno",
        }
    }

    /// Color por defecto (Catppuccin Mocha) si el perfil no lleva uno.
    pub fn color(self) -> Option<&'static str> {
        match self {
            Entorno::Desarrollo => Some("#a6e3a1"),
            Entorno::Pruebas => Some("#f9e2af"),
            Entorno::Produccion => Some("#f38ba8"),
            Entorno::Ninguno => None,
        }
    }
}

/// Cuándo se pide confirmación antes de guardar cambios o ejecutar
/// sentencias que modifican.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confirmar {
    /// Siempre en producción; en el resto solo lo peligroso (UPDATE o
    /// DELETE sin WHERE, DROP, TRUNCATE).
    #[default]
    Auto,
    /// Toda sentencia que modifique datos o estructura.
    Siempre,
    /// Solo lo peligroso, también en producción.
    Peligroso,
}

/// De dónde sale la contraseña de la base de datos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Autenticacion {
    /// Guardada en el llavero.
    #[default]
    Llavero,
    /// Se pregunta al conectar y no se guarda.
    Preguntar,
    /// Sin contraseña (SQLite, `trust`, socket con `peer`).
    Ninguna,
}

/// Modo TLS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModoTls {
    Desactivado,
    /// Cifrar si el servidor lo admite, sin verificar el certificado.
    #[default]
    Preferido,
    /// Cifrar siempre, sin verificar el certificado.
    Requerido,
    /// Cifrar y verificar la autoridad (CA).
    VerificarCa,
    /// Cifrar, verificar la autoridad y el nombre del servidor.
    VerificarTodo,
}

/// Opciones TLS.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OpcionesTls {
    #[serde(default)]
    pub modo: ModoTls,
    /// Certificado de la autoridad (PEM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<PathBuf>,
    /// Certificado y clave del cliente (PEM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificado: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clave: Option<PathBuf>,
}

/// Autenticación SSH.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutenticacionSsh {
    /// Agente SSH (`SSH_AUTH_SOCK`).
    #[default]
    Agente,
    /// Clave privada (la frase, si la tiene, en el llavero o preguntada).
    Clave,
    /// Contraseña (en el llavero o preguntada).
    Contrasena,
}

/// Túnel SSH.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpcionesSsh {
    pub host: String,
    #[serde(default = "puerto_ssh")]
    pub puerto: u16,
    pub usuario: String,
    #[serde(default)]
    pub autenticacion: AutenticacionSsh,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clave_privada: Option<PathBuf>,
    /// Guardar la contraseña o la frase en el llavero (si no, se pregunta).
    #[serde(default = "verdadero")]
    pub guardar_secreto: bool,
    /// Segundos entre mensajes para mantener viva la conexión (0 = nunca).
    #[serde(default = "mantener_ssh")]
    pub mantener_vivo_s: u32,
}

fn puerto_ssh() -> u16 {
    22
}
fn mantener_ssh() -> u32 {
    30
}
fn verdadero() -> bool {
    true
}

/// Perfil de conexión.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerfilConexion {
    pub id: Uuid,
    pub nombre: String,
    pub motor: Motor,
    /// Servidor (nombre o IP) o ruta de un socket unix (empieza por `/`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
    /// `None` = el del motor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub puerto: Option<u16>,
    /// Base de datos inicial (vacía = la del usuario / ninguna).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub usuario: String,
    #[serde(default)]
    pub autenticacion: Autenticacion,
    /// Archivo de SQLite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archivo: Option<PathBuf>,
    /// Instancia con nombre de SQL Server (`SERVIDOR\INSTANCIA`, usa SQL
    /// Browser).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instancia: Option<String>,
    #[serde(default)]
    pub entorno: Entorno,
    /// Color propio (`#rrggbb`); si no, el del entorno.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Carpeta en el árbol de conexiones (`Clientes/ACME`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub carpeta: String,
    #[serde(default)]
    pub solo_lectura: bool,
    #[serde(default)]
    pub confirmar: Confirmar,
    /// Confirmación automática de cada sentencia. Si es falso, la sesión
    /// abre transacción al primer cambio y la barra muestra
    /// «Confirmar / Deshacer».
    #[serde(default = "verdadero")]
    pub autocommit: bool,
    /// Segundos para conectar.
    #[serde(default = "espera_conexion")]
    pub espera_conexion_s: u32,
    #[serde(default)]
    pub tls: OpcionesTls,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<OpcionesSsh>,
    /// Parámetros propios del controlador (`application_name`,
    /// `sslnegotiation`, `TrustServerCertificate`…).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub opciones: BTreeMap<String, String>,
    /// Esquemas o bases que se muestran en el árbol (vacío = todos los que
    /// no son del sistema).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filtro_esquemas: Vec<String>,
    /// Notas libres del usuario.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notas: String,
}

fn espera_conexion() -> u32 {
    15
}

impl PerfilConexion {
    /// Perfil nuevo con valores por defecto para el motor.
    pub fn nuevo(nombre: &str, motor: Motor) -> Self {
        PerfilConexion {
            id: Uuid::new_v4(),
            nombre: nombre.into(),
            motor,
            host: if motor == Motor::Sqlite { String::new() } else { "localhost".into() },
            puerto: None,
            base: String::new(),
            usuario: String::new(),
            autenticacion: if motor == Motor::Sqlite { Autenticacion::Ninguna } else { Autenticacion::Llavero },
            archivo: None,
            instancia: None,
            entorno: Entorno::Desarrollo,
            color: None,
            carpeta: String::new(),
            solo_lectura: false,
            confirmar: Confirmar::Auto,
            autocommit: true,
            espera_conexion_s: espera_conexion(),
            tls: OpcionesTls::default(),
            ssh: None,
            opciones: BTreeMap::new(),
            filtro_esquemas: Vec::new(),
            notas: String::new(),
        }
    }

    /// Puerto efectivo.
    pub fn puerto_efectivo(&self) -> Option<u16> {
        self.puerto.or(self.motor.puerto_por_defecto())
    }

    /// Color efectivo.
    pub fn color_efectivo(&self) -> Option<&str> {
        self.color.as_deref().or(self.entorno.color())
    }

    /// ¿Hay que confirmar toda sentencia que modifique?
    pub fn confirma_todo(&self) -> bool {
        match self.confirmar {
            Confirmar::Siempre => true,
            Confirmar::Auto => self.entorno == Entorno::Produccion,
            Confirmar::Peligroso => false,
        }
    }

    /// Descripción corta del destino: `usuario@host:puerto/base` o la ruta.
    pub fn destino_legible(&self) -> String {
        if self.motor == Motor::Sqlite {
            return self.archivo.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        }
        let mut s = String::new();
        if !self.usuario.is_empty() {
            s.push_str(&self.usuario);
            s.push('@');
        }
        s.push_str(&self.host);
        if let Some(p) = self.puerto {
            s.push_str(&format!(":{p}"));
        }
        if !self.base.is_empty() {
            s.push('/');
            s.push_str(&self.base);
        }
        if let Some(ssh) = &self.ssh {
            s.push_str(&format!(" (vía {})", ssh.host));
        }
        s
    }

    /// Comprueba los campos obligatorios. Mensajes en español para el
    /// formulario.
    pub fn validar(&self) -> std::result::Result<(), Vec<String>> {
        let mut e = Vec::new();
        if self.nombre.trim().is_empty() {
            e.push("El nombre no puede estar vacío.".to_string());
        }
        match self.motor {
            Motor::Sqlite if self.archivo.is_none() => e.push("Elija el archivo de la base de datos.".into()),
            Motor::Sqlite => {}
            _ if self.host.trim().is_empty() => e.push("Indique el servidor.".into()),
            _ => {}
        }
        if let Some(c) = &self.color {
            let ok = c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|x| x.is_ascii_hexdigit());
            if !ok {
                e.push("El color debe tener la forma #rrggbb.".into());
            }
        }
        if e.is_empty() { Ok(()) } else { Err(e) }
    }
}

/// Contenido de `conexiones.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivoConexiones {
    pub version: u32,
    #[serde(default, rename = "conexion")]
    pub conexiones: Vec<PerfilConexion>,
}

/// Almacén de perfiles.
#[derive(Debug, Clone)]
pub struct Perfiles {
    ruta: PathBuf,
    pub conexiones: Vec<PerfilConexion>,
}

impl Perfiles {
    /// Lee el archivo; si no existe, empieza vacío.
    pub fn cargar(ruta: &Path) -> Result<Perfiles> {
        let conexiones = match std::fs::read_to_string(ruta) {
            Ok(t) => {
                let a: ArchivoConexiones =
                    toml::from_str(&t).map_err(|e| Error::Configuracion(format!("{}: {e}", ruta.display())))?;
                if a.version > VERSION_FORMATO {
                    return Err(Error::Configuracion(format!(
                        "{} es de una versión más nueva de DBcontroler ({})",
                        ruta.display(),
                        a.version
                    )));
                }
                a.conexiones
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Perfiles { ruta: ruta.to_path_buf(), conexiones })
    }

    /// Guarda el archivo de forma atómica (600).
    pub fn guardar(&self) -> Result<()> {
        let a = ArchivoConexiones { version: VERSION_FORMATO, conexiones: self.conexiones.clone() };
        let t = toml::to_string_pretty(&a).map_err(|e| Error::Configuracion(e.to_string()))?;
        let cabecera = "# Conexiones de DBcontroler. Las contraseñas están en el llavero del sistema.\n\n";
        crate::rutas::escribir_atomico(&self.ruta, format!("{cabecera}{t}").as_bytes())
    }

    pub fn ruta(&self) -> &Path {
        &self.ruta
    }

    pub fn buscar(&self, id: Uuid) -> Option<&PerfilConexion> {
        self.conexiones.iter().find(|p| p.id == id)
    }

    /// Añade o reemplaza (por `id`).
    pub fn poner(&mut self, perfil: PerfilConexion) {
        match self.conexiones.iter_mut().find(|p| p.id == perfil.id) {
            Some(p) => *p = perfil,
            None => self.conexiones.push(perfil),
        }
    }

    /// Quita un perfil. Devuelve si existía. (Los secretos del llavero los
    /// borra quien llama, con [`crate::secretos::Llavero::borrar_perfil`].)
    pub fn quitar(&mut self, id: Uuid) -> bool {
        let n = self.conexiones.len();
        self.conexiones.retain(|p| p.id != id);
        n != self.conexiones.len()
    }

    /// Carpetas distintas, ordenadas (para el árbol de conexiones).
    pub fn carpetas(&self) -> Vec<String> {
        let mut v: Vec<String> =
            self.conexiones.iter().map(|p| p.carpeta.clone()).filter(|c| !c.is_empty()).collect();
        v.sort();
        v.dedup();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ida_y_vuelta() {
        let d = tempfile::tempdir().unwrap();
        let ruta = d.path().join("conexiones.toml");
        let mut p = Perfiles::cargar(&ruta).unwrap();
        assert!(p.conexiones.is_empty());
        let mut a = PerfilConexion::nuevo("Tienda", Motor::Postgres);
        a.base = "tienda".into();
        a.entorno = Entorno::Produccion;
        a.ssh = Some(OpcionesSsh {
            host: "bastion.ejemplo.org".into(),
            puerto: 22,
            usuario: "admin".into(),
            autenticacion: AutenticacionSsh::Agente,
            clave_privada: None,
            guardar_secreto: true,
            mantener_vivo_s: 30,
        });
        let mut b = PerfilConexion::nuevo("Biblioteca", Motor::Sqlite);
        b.archivo = Some("/tmp/biblioteca.sqlite".into());
        p.poner(a.clone());
        p.poner(b.clone());
        p.guardar().unwrap();
        let q = Perfiles::cargar(&ruta).unwrap();
        assert_eq!(q.conexiones, vec![a.clone(), b]);
        assert!(q.buscar(a.id).unwrap().confirma_todo());
        let texto = std::fs::read_to_string(&ruta).unwrap();
        assert!(texto.contains("[[conexion]]"));
        assert!(texto.contains("motor = \"postgres\""));
    }

    #[test]
    fn validacion() {
        let p = PerfilConexion::nuevo("", Motor::Sqlite);
        assert_eq!(p.validar().unwrap_err().len(), 2);
        let mut q = PerfilConexion::nuevo("x", Motor::MySql);
        q.color = Some("rojo".into());
        assert!(q.validar().is_err());
    }
}
