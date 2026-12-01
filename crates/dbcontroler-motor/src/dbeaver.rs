//! Importar conexiones de DBeaver (`data-sources.json`).
//!
//! Se buscan los espacios de trabajo habituales (instalación normal,
//! Flatpak y Snap). Se importan nombre, motor, servidor, puerto, base,
//! usuario, carpeta, tipo de conexión (producción, pruebas, desarrollo),
//! color, solo lectura, opciones del controlador y túnel SSH.
//!
//! Las contraseñas de DBeaver están en `credentials-config.json`, cifradas
//! con una clave fija y pública del propio DBeaver (no es una protección
//! real). Solo se leen si el usuario marca «Importar también las
//! contraseñas»; se guardan directamente en el llavero y se recomienda
//! cambiar en DBeaver a un almacén seguro.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::perfil::{Autenticacion, AutenticacionSsh, Entorno, ModoTls, OpcionesSsh, PerfilConexion};
use crate::secretos::{Secreto, SecretosPerfil};
use crate::valor::Motor;
use crate::{Error, Result};

/// Conexión importada.
#[derive(Debug, Clone)]
pub struct ConexionImportada {
    pub perfil: PerfilConexion,
    /// Identificador en DBeaver (para no importar dos veces).
    pub id_dbeaver: String,
    pub secretos: SecretosPerfil,
    /// Lo que no se ha podido trasladar («controlador Oracle no
    /// admitido», «perfil de red proxy ignorado»…).
    pub avisos: Vec<String>,
}

/// Resultado de leer un espacio de trabajo.
#[derive(Debug, Clone, Default)]
pub struct ImportacionDbeaver {
    pub conexiones: Vec<ConexionImportada>,
    /// Conexiones de motores no admitidos (nombre, controlador).
    pub omitidas: Vec<(String, String)>,
}

/// `data-sources.json` encontrados en las ubicaciones habituales:
///
/// * `~/.local/share/DBeaverData/workspace6/*/.dbeaver/`
/// * `~/.var/app/io.dbeaver.DBeaverCommunity/data/DBeaverData/workspace6/*/.dbeaver/`
/// * `~/snap/dbeaver-ce/current/.local/share/DBeaverData/workspace6/*/.dbeaver/`
pub fn buscar(home: &Path) -> Vec<PathBuf> {
    let raices = [
        home.join(".local/share/DBeaverData/workspace6"),
        home.join(".var/app/io.dbeaver.DBeaverCommunity/data/DBeaverData/workspace6"),
        home.join("snap/dbeaver-ce/current/.local/share/DBeaverData/workspace6"),
    ];
    let mut r = Vec::new();
    for raiz in raices {
        let Ok(proyectos) = std::fs::read_dir(&raiz) else { continue };
        let mut encontrados: Vec<PathBuf> = proyectos
            .flatten()
            .map(|p| p.path().join(".dbeaver/data-sources.json"))
            .filter(|p| p.is_file())
            .collect();
        encontrados.sort();
        r.extend(encontrados);
    }
    r
}

/// Clave fija con la que DBeaver cifra `credentials-config.json` (es
/// pública: está en su código fuente).
const CLAVE_DBEAVER: [u8; 16] = [0xba, 0xbb, 0x4a, 0x9f, 0x77, 0x4a, 0xb8, 0x53, 0xc9, 0x6c, 0x2d, 0x65, 0x3d, 0xfe, 0x54, 0x4a];

/// Lee un `data-sources.json` (y, con `con_contrasenas`, el
/// `credentials-config.json` de la misma carpeta).
pub fn leer(data_sources: &Path, con_contrasenas: bool) -> Result<ImportacionDbeaver> {
    let texto = std::fs::read_to_string(data_sources)?;
    let raiz: Value = serde_json::from_str(&texto).map_err(|e| Error::Formato(format!("{}: {e}", data_sources.display())))?;
    let credenciales: Value = if con_contrasenas {
        let ruta = data_sources.with_file_name("credentials-config.json");
        match std::fs::read(&ruta) {
            Ok(b) => serde_json::from_str(&descifrar_credenciales(&b)?).map_err(|e| Error::Formato(format!("credenciales de DBeaver: {e}")))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
            Err(e) => return Err(e.into()),
        }
    } else {
        Value::Null
    };
    let tipos = raiz.get("connection-types").cloned().unwrap_or(Value::Null);
    let mut r = ImportacionDbeaver::default();
    let Some(conexiones) = raiz.get("connections").and_then(Value::as_object) else { return Ok(r) };
    for (id, c) in conexiones {
        let nombre = texto_de(c, "name").unwrap_or_else(|| id.clone());
        let proveedor = texto_de(c, "provider").unwrap_or_default().to_ascii_lowercase();
        let controlador = texto_de(c, "driver").unwrap_or_default().to_ascii_lowercase();
        let Some(motor) = motor_de(&proveedor, &controlador) else {
            r.omitidas.push((nombre, if controlador.is_empty() { proveedor } else { controlador }));
            continue;
        };
        r.conexiones.push(convertir(id, c, motor, &tipos, &credenciales));
    }
    r.conexiones.sort_by(|a, b| crate::valor::comparar_natural(&a.perfil.nombre, &b.perfil.nombre));
    Ok(r)
}

fn texto_de(v: &Value, clave: &str) -> Option<String> {
    match v.get(clave)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Motor a partir del proveedor y el controlador de DBeaver.
fn motor_de(proveedor: &str, controlador: &str) -> Option<Motor> {
    if controlador.contains("mariadb") || proveedor == "mariadb" {
        return Some(Motor::MariaDb);
    }
    match proveedor {
        "mysql" => Some(Motor::MySql),
        "postgresql" | "postgres" => Some(Motor::Postgres),
        "sqlite" => Some(Motor::Sqlite),
        "sqlserver" | "mssql" => Some(Motor::SqlServer),
        "generic" if controlador.contains("sqlite") => Some(Motor::Sqlite),
        "generic" if controlador.contains("jtds") || controlador.contains("mssql") => Some(Motor::SqlServer),
        _ if controlador.contains("sqlite") => Some(Motor::Sqlite),
        _ if controlador.contains("postgres") => Some(Motor::Postgres),
        _ if controlador.starts_with("mysql") => Some(Motor::MySql),
        _ if controlador.contains("sqlserver") || controlador.contains("mssql") => Some(Motor::SqlServer),
        _ => None,
    }
}

fn convertir(id: &str, c: &Value, motor: Motor, tipos: &Value, credenciales: &Value) -> ConexionImportada {
    let nombre = texto_de(c, "name").unwrap_or_else(|| id.to_string());
    let mut p = PerfilConexion::nuevo(&nombre, motor);
    let mut avisos = Vec::new();
    let conf = c.get("configuration").cloned().unwrap_or(Value::Null);
    let cred = credenciales.get(id).cloned().unwrap_or(Value::Null);
    let cred_base = cred.get("#connection").cloned().unwrap_or(Value::Null);
    if motor == Motor::Sqlite {
        let ruta = texto_de(&conf, "database")
            .or_else(|| texto_de(&conf, "url").and_then(|u| u.strip_prefix("jdbc:sqlite:").map(str::to_string)))
            .unwrap_or_default();
        p.archivo = (!ruta.is_empty()).then(|| PathBuf::from(ruta));
    } else {
        if let Some(h) = texto_de(&conf, "host") {
            p.host = h;
        }
        p.puerto = texto_de(&conf, "port").and_then(|x| x.parse().ok()).filter(|x| Some(*x) != motor.puerto_por_defecto());
        p.base = texto_de(&conf, "database").unwrap_or_default();
        p.usuario = texto_de(&conf, "user").or_else(|| texto_de(&cred_base, "user")).unwrap_or_default();
        if motor == Motor::SqlServer
            && let Some((h, instancia)) = p.host.split_once('\\')
        {
            p.instancia = Some(instancia.to_string());
            p.host = h.to_string();
        }
        if p.host.is_empty() && texto_de(&conf, "url").is_some() {
            avisos.push("la conexión usa una URL JDBC propia: revise el servidor y el puerto".to_string());
        }
    }
    p.carpeta = texto_de(c, "folder").unwrap_or_default();
    p.solo_lectura = c.get("read-only").and_then(Value::as_bool).unwrap_or(false);
    let tipo = texto_de(&conf, "type").unwrap_or_else(|| "dev".into());
    p.entorno = match tipo.as_str() {
        "prod" => Entorno::Produccion,
        "test" => Entorno::Pruebas,
        "dev" => Entorno::Desarrollo,
        _ => Entorno::Ninguno,
    };
    if let Some(t) = tipos.get(&tipo) {
        if let Some(rgb) = texto_de(t, "color").and_then(|c| color_rgb(&c)) {
            p.color = Some(rgb);
        }
        if let Some(a) = t.get("auto-commit").and_then(Value::as_bool) {
            p.autocommit = a;
        }
    }
    // Por seguridad, producción sin confirmación automática (DISENO §6).
    if p.entorno == Entorno::Produccion {
        p.autocommit = false;
    }
    if let Some(c) = texto_de(&conf, "color") {
        p.color = color_rgb(&c).or(p.color);
    }
    // Propiedades JDBC: las de cifrado se traducen al modo TLS; las demás
    // solo pasan si parecen variables de sesión del servidor
    // (`search_path`, `statement_timeout`…), no opciones del controlador
    // JDBC (`loginTimeout`, `useSSL`…), que el servidor rechazaría.
    let mut omitidas = Vec::new();
    for (clave, valor) in conf.get("properties").and_then(Value::as_object).into_iter().flatten() {
        let v = match valor {
            Value::String(t) => t.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            _ => continue,
        };
        if let Some(modo) = tls_de_propiedad(motor, clave, &v) {
            p.tls.modo = modo;
        } else if clave == "currentSchema" && motor == Motor::Postgres {
            p.opciones.insert("search_path".into(), v);
        } else if variable_de_sesion(clave) {
            p.opciones.insert(clave.clone(), v);
        } else {
            omitidas.push(clave.clone());
        }
    }
    if !omitidas.is_empty() {
        omitidas.sort();
        avisos.push(format!("se han omitido propiedades del controlador JDBC que no son del servidor: {}", omitidas.join(", ")));
    }
    let mut secretos = SecretosPerfil::default();
    let guarda = c.get("save-password").and_then(Value::as_bool).unwrap_or(false);
    if let Some(clave) = texto_de(&cred_base, "password") {
        secretos.base = Some(Secreto::new(clave));
    }
    p.autenticacion = if motor == Motor::Sqlite {
        Autenticacion::Ninguna
    } else if guarda || secretos.base.is_some() {
        Autenticacion::Llavero
    } else {
        Autenticacion::Preguntar
    };
    // Túnel SSH.
    if let Some(h) = conf.get("handlers").and_then(Value::as_object) {
        for (nombre_h, manejador) in h {
            if manejador.get("enabled").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            if nombre_h == "ssl" {
                let props = manejador.get("properties").cloned().unwrap_or(Value::Null);
                if let Some(modo) = tls_de_manejador(&props) {
                    p.tls.modo = modo;
                }
                let ruta = |claves: &[&str]| claves.iter().find_map(|k| texto_de(&props, k)).filter(|x| !x.is_empty()).map(PathBuf::from);
                p.tls.ca = ruta(&["ssl.ca.cert", "sslRootCert", "ssl.ca"]).or(p.tls.ca.take());
                p.tls.certificado = ruta(&["ssl.client.cert", "sslCert"]).or(p.tls.certificado.take());
                p.tls.clave = ruta(&["ssl.client.key", "sslKey"]).or(p.tls.clave.take());
                continue;
            }
            if nombre_h != "ssh_tunnel" {
                avisos.push(format!("se ha omitido el ajuste de red «{nombre_h}» (no admitido)"));
                continue;
            }
            let props = manejador.get("properties").cloned().unwrap_or(Value::Null);
            let cred_ssh = cred.get("network/ssh_tunnel").cloned().unwrap_or(Value::Null);
            let autenticacion = match texto_de(&props, "authType").unwrap_or_default().to_ascii_uppercase().as_str() {
                "PUBLIC_KEY" => AutenticacionSsh::Clave,
                "AGENT" => AutenticacionSsh::Agente,
                _ => AutenticacionSsh::Contrasena,
            };
            let usuario = texto_de(&cred_ssh, "user").or_else(|| texto_de(&props, "user")).unwrap_or_default();
            p.ssh = Some(OpcionesSsh {
                host: texto_de(&props, "host").unwrap_or_default(),
                puerto: texto_de(&props, "port").and_then(|x| x.parse().ok()).unwrap_or(22),
                usuario,
                autenticacion,
                clave_privada: texto_de(&props, "keyPath").map(PathBuf::from),
                guardar_secreto: manejador.get("save-password").and_then(Value::as_bool).unwrap_or(false),
                mantener_vivo_s: texto_de(&props, "aliveInterval").and_then(|x| x.parse::<u32>().ok()).map(|ms| ms / 1000).unwrap_or(30),
            });
            if let Some(s) = texto_de(&cred_ssh, "password") {
                match autenticacion {
                    AutenticacionSsh::Clave => secretos.frase_ssh = Some(Secreto::new(s)),
                    _ => secretos.ssh = Some(Secreto::new(s)),
                }
            }
        }
    }
    if let Some(b) = conf.get("bootstrap").and_then(Value::as_object)
        && b.get("initQueries").and_then(Value::as_array).is_some_and(|q| !q.is_empty())
    {
        avisos.push("las consultas iniciales de DBeaver no se importan".into());
    }
    ConexionImportada { perfil: p, id_dbeaver: id.to_string(), secretos, avisos }
}

/// `"247,159,129"` → `#f79f81`.
fn color_rgb(t: &str) -> Option<String> {
    if t.starts_with('#') && t.len() == 7 {
        return Some(t.to_ascii_lowercase());
    }
    let v: Vec<u8> = t.split(',').map(|x| x.trim().parse().ok()).collect::<Option<_>>()?;
    (v.len() == 3).then(|| format!("#{:02x}{:02x}{:02x}", v[0], v[1], v[2]))
}

/// Descifra `credentials-config.json` (AES-128-CBC; el vector inicial son
/// los primeros 16 bytes). Devuelve el JSON en claro.
pub fn descifrar_credenciales(cifrado: &[u8]) -> Result<String> {
    use cbc::cipher::block_padding::Pkcs7;
    use cbc::cipher::{BlockModeDecrypt, KeyIvInit};
    if cifrado.len() < 32 || cifrado.len() % 16 != 0 {
        return Err(Error::Formato("las credenciales de DBeaver no tienen el formato esperado".into()));
    }
    let (iv, datos) = cifrado.split_at(16);
    let descifrador = cbc::Decryptor::<aes::Aes128>::new_from_slices(&CLAVE_DBEAVER, iv)
        .map_err(|_| Error::Interno("clave de DBeaver no válida".into()))?;
    let mut claro = descifrador
        .decrypt_padded_vec::<Pkcs7>(datos)
        .map_err(|_| Error::Formato("no se pudieron descifrar las credenciales de DBeaver".into()))?;
    let r = String::from_utf8(claro.clone()).map_err(|_| Error::Formato("las credenciales de DBeaver no son texto".into()));
    zeroize::Zeroize::zeroize(&mut claro);
    r
}

/// Modo TLS de una propiedad JDBC de cifrado (`sslmode`, `sslMode`,
/// `useSSL`, `ssl`, `encrypt`…).
fn tls_de_propiedad(motor: Motor, clave: &str, valor: &str) -> Option<ModoTls> {
    let v = valor.trim().to_ascii_lowercase();
    let verdad = matches!(v.as_str(), "true" | "1" | "yes");
    match clave.to_ascii_lowercase().as_str() {
        "sslmode" | "ssl.mode" => modo_por_nombre(&v),
        "usessl" | "ssl" | "requiressl" if motor != Motor::SqlServer => Some(if verdad { ModoTls::Requerido } else { ModoTls::Desactivado }),
        "verifyservercertificate" if verdad => Some(ModoTls::VerificarCa),
        "encrypt" if motor == Motor::SqlServer => Some(if verdad || v == "strict" { ModoTls::Requerido } else { ModoTls::Preferido }),
        _ => None,
    }
}

/// `disable`, `prefer`, `require`, `verify-ca`, `verify-full` (PostgreSQL)
/// o `DISABLED`, `PREFERRED`, `REQUIRED`, `VERIFY_CA`, `VERIFY_IDENTITY`
/// (MySQL).
fn modo_por_nombre(v: &str) -> Option<ModoTls> {
    Some(match v.replace('_', "-").as_str() {
        "disable" | "disabled" => ModoTls::Desactivado,
        "allow" | "prefer" | "preferred" => ModoTls::Preferido,
        "require" | "required" => ModoTls::Requerido,
        "verify-ca" => ModoTls::VerificarCa,
        "verify-full" | "verify-identity" => ModoTls::VerificarTodo,
        _ => return None,
    })
}

/// Modo TLS del manejador «ssl» de DBeaver.
fn tls_de_manejador(props: &Value) -> Option<ModoTls> {
    if let Some(m) = ["sslMode", "ssl.mode", "sslmode"].iter().find_map(|k| texto_de(props, k)) {
        return modo_por_nombre(&m.to_ascii_lowercase());
    }
    let si = |k: &str| props.get(k).is_some_and(|v| v.as_bool() == Some(true) || v.as_str() == Some("true"));
    if si("ssl.verify.server") || si("verifyServerCertificate") {
        Some(ModoTls::VerificarTodo)
    } else if si("ssl.require") || si("requireSSL") {
        Some(ModoTls::Requerido)
    } else {
        Some(ModoTls::Preferido)
    }
}

/// ¿Parece una variable de sesión del servidor? (minúsculas, cifras, `_` y
/// `.` para las de extensiones; las propiedades JDBC van en camelCase o
/// son de las conocidas del controlador).
pub(crate) fn variable_de_sesion(clave: &str) -> bool {
    const JDBC: &[&str] = &[
        "ssl", "sslmode", "sslfactory", "sslcert", "sslkey", "sslrootcert", "sslpassword", "sslhostnameverifier", "options",
        "user", "password", "loggerlevel", "loggerfile", "charset", "encrypt", "integratedsecurity", "authentication",
    ];
    let mut c = clave.chars();
    matches!(c.next(), Some(x) if x.is_ascii_lowercase() || x == '_')
        && clave.chars().all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || x == '_' || x == '.')
        && !JDBC.contains(&clave)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cifra como DBeaver (para las pruebas).
    fn cifrar(claro: &str) -> Vec<u8> {
        use cbc::cipher::block_padding::Pkcs7;
        use cbc::cipher::{BlockModeEncrypt, KeyIvInit};
        let iv = [7u8; 16];
        let c = cbc::Encryptor::<aes::Aes128>::new_from_slices(&CLAVE_DBEAVER, &iv).unwrap();
        let mut r = iv.to_vec();
        r.extend(c.encrypt_padded_vec::<Pkcs7>(claro.as_bytes()));
        r
    }

    const DATOS: &str = r#"{
      "folders": {"Clientes": {}},
      "connections": {
        "postgres-jdbc-1": {
          "provider": "postgresql", "driver": "postgres-jdbc", "name": "Tienda", "save-password": true, "folder": "Clientes",
          "configuration": {"host": "db.ejemplo.org", "port": "5433", "database": "tienda", "type": "prod",
            "properties": {"sslmode": "require"},
            "handlers": {"ssh_tunnel": {"type": "TUNNEL", "enabled": true, "save-password": true,
              "properties": {"host": "bastion.ejemplo.org", "port": "2222", "authType": "PASSWORD"}}}}
        },
        "mariaDB-2": {"provider": "mysql", "driver": "mariaDB", "name": "Blog", "read-only": true,
          "configuration": {"host": "localhost", "port": "3306", "database": "blog", "user": "lector", "type": "dev"}},
        "sqlite_jdbc-3": {"provider": "generic", "driver": "sqlite_jdbc", "name": "Biblioteca",
          "configuration": {"database": "/datos/biblioteca.sqlite", "url": "jdbc:sqlite:/datos/biblioteca.sqlite", "type": "test"}},
        "mssql-4": {"provider": "sqlserver", "driver": "microsoft", "name": "Contabilidad",
          "configuration": {"host": "srv\\CONTA", "database": "conta", "type": "dev"}},
        "oracle-5": {"provider": "oracle", "driver": "oracle_thin", "name": "Viejo", "configuration": {}}
      },
      "connection-types": {"prod": {"name": "Producción", "color": "247,159,129", "auto-commit": true}}
    }"#;

    #[test]
    fn propiedades_jdbc_y_tls() {
        assert_eq!(tls_de_propiedad(Motor::Postgres, "sslmode", "verify-full"), Some(ModoTls::VerificarTodo));
        assert_eq!(tls_de_propiedad(Motor::MySql, "sslMode", "VERIFY_IDENTITY"), Some(ModoTls::VerificarTodo));
        assert_eq!(tls_de_propiedad(Motor::MySql, "useSSL", "true"), Some(ModoTls::Requerido));
        assert_eq!(tls_de_propiedad(Motor::SqlServer, "encrypt", "true"), Some(ModoTls::Requerido));
        assert_eq!(tls_de_propiedad(Motor::Postgres, "loginTimeout", "10"), None);
        assert!(variable_de_sesion("search_path"));
        assert!(variable_de_sesion("statement_timeout"));
        assert!(variable_de_sesion("pg_trgm.similarity_threshold"));
        assert!(!variable_de_sesion("loginTimeout"));
        assert!(!variable_de_sesion("sslfactory"));
        assert!(!variable_de_sesion("allowPublicKeyRetrieval"));
    }

    #[test]
    fn importa_conexiones() {
        let d = tempfile::tempdir().unwrap();
        let ruta = d.path().join("data-sources.json");
        std::fs::write(&ruta, DATOS).unwrap();
        let credenciales = r##"{"postgres-jdbc-1": {"#connection": {"user": "ana", "password": "s3creta"},
            "network/ssh_tunnel": {"user": "admin", "password": "otra"}}}"##;
        std::fs::write(d.path().join("credentials-config.json"), cifrar(credenciales)).unwrap();
        let r = leer(&ruta, true).unwrap();
        assert_eq!(r.omitidas, vec![("Viejo".to_string(), "oracle_thin".to_string())]);
        let nombres: Vec<&str> = r.conexiones.iter().map(|c| c.perfil.nombre.as_str()).collect();
        assert_eq!(nombres, vec!["Biblioteca", "Blog", "Contabilidad", "Tienda"]);
        let t = &r.conexiones[3];
        assert_eq!(t.perfil.motor, Motor::Postgres);
        assert_eq!((t.perfil.host.as_str(), t.perfil.puerto, t.perfil.base.as_str()), ("db.ejemplo.org", Some(5433), "tienda"));
        assert_eq!(t.perfil.usuario, "ana");
        assert_eq!(t.perfil.entorno, Entorno::Produccion);
        assert!(!t.perfil.autocommit, "producción se importa sin autocommit");
        assert_eq!(t.perfil.color.as_deref(), Some("#f79f81"));
        assert_eq!(t.perfil.carpeta, "Clientes");
        // sslmode de JDBC pasa al modo TLS del perfil, no a las opciones.
        assert_eq!(t.perfil.tls.modo, ModoTls::Requerido);
        assert!(!t.perfil.opciones.contains_key("sslmode"));
        assert_eq!(t.secretos.base.as_ref().unwrap().exponer(), "s3creta");
        let ssh = t.perfil.ssh.as_ref().unwrap();
        assert_eq!((ssh.host.as_str(), ssh.puerto, ssh.usuario.as_str()), ("bastion.ejemplo.org", 2222, "admin"));
        assert_eq!(t.secretos.ssh.as_ref().unwrap().exponer(), "otra");
        let b = &r.conexiones[1];
        assert_eq!(b.perfil.motor, Motor::MariaDb);
        assert!(b.perfil.solo_lectura);
        assert_eq!(b.perfil.puerto, None);
        assert_eq!(b.perfil.autenticacion, Autenticacion::Preguntar);
        let s = &r.conexiones[0];
        assert_eq!(s.perfil.motor, Motor::Sqlite);
        assert_eq!(s.perfil.archivo.as_deref(), Some(Path::new("/datos/biblioteca.sqlite")));
        assert_eq!(s.perfil.entorno, Entorno::Pruebas);
        let m = &r.conexiones[2];
        assert_eq!((m.perfil.host.as_str(), m.perfil.instancia.as_deref()), ("srv", Some("CONTA")));
        // Sin contraseñas: no se lee el archivo cifrado.
        let r = leer(&ruta, false).unwrap();
        assert!(r.conexiones.iter().all(|c| c.secretos.base.is_none()));
        assert!(descifrar_credenciales(b"corto").is_err());
    }

    #[test]
    fn busca_espacios_de_trabajo() {
        let d = tempfile::tempdir().unwrap();
        let normal = d.path().join(".local/share/DBeaverData/workspace6/General/.dbeaver");
        let flatpak = d.path().join(".var/app/io.dbeaver.DBeaverCommunity/data/DBeaverData/workspace6/Otro/.dbeaver");
        for c in [&normal, &flatpak] {
            std::fs::create_dir_all(c).unwrap();
            std::fs::write(c.join("data-sources.json"), "{}").unwrap();
        }
        assert_eq!(buscar(d.path()), vec![normal.join("data-sources.json"), flatpak.join("data-sources.json")]);
    }
}
