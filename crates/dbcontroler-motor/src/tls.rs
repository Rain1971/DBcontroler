//! Fallos de TLS y reserva sin cifrar del modo «preferido».
//!
//! rustls solo admite TLS 1.2 y 1.3 con cifrados AEAD (AES-GCM y
//! ChaCha20-Poly1305). Un servidor que solo ofrece TLS 1.0 o 1.1, o cifrados
//! CBC antiguos (MySQL 5.5 a 5.7 compilados con yaSSL, PostgreSQL con
//! `ssl_ciphers` restringido…), anuncia TLS pero el acuerdo falla con una
//! alerta (`HandshakeFailure`, `ProtocolVersion`…).
//!
//! * [`es_negociacion`] y [`texto_es_negociacion`] distinguen ese fallo de
//!   negociación de los demás (certificado no válido al verificar, red,
//!   contraseña), que nunca provocan un reintento sin cifrar.
//! * [`con_reserva`]: en el modo [`ModoTls::Preferido`], y solo en él, si el
//!   primer intento falla por negociación se repite una vez sin TLS, igual
//!   que hacen libpq y Connector/J con `sslmode=prefer` y `useSSL`. En los
//!   modos que exigen cifrado no hay reintento nunca.
//! * [`explicar_negociacion`]: el mensaje para el usuario.

use std::future::Future;

use crate::perfil::ModoTls;
use crate::{Error, Result};

/// Marca de una sesión que va sin cifrar porque el servidor solo ofrece un
/// cifrado que DBcontroler rechaza.
pub const MARCA_CIFRADO_ANTIGUO: &str = "sin cifrar (el servidor solo ofrece un cifrado antiguo)";

/// Alertas del servidor que indican que no hay versión o cifrado en común.
/// Las de certificado del cliente (`BadCertificate`, `UnknownCA`,
/// `AccessDenied`…) no cuentan: son de identidad, no de negociación.
const ALERTAS_DE_NEGOCIACION: [&str; 6] =
    ["HandshakeFailure", "ProtocolVersion", "InsufficientSecurity", "IllegalParameter", "DecodeError", "UnsupportedExtension"];

/// ¿Es un fallo al acordar la versión o el cifrado (o un certificado del
/// servidor que rustls no sabe leer)?
pub fn es_negociacion(e: &rustls::Error) -> bool {
    use rustls::{AlertDescription as A, CertificateError as C, Error as R};
    match e {
        R::AlertReceived(a) => matches!(
            a,
            A::HandshakeFailure | A::ProtocolVersion | A::InsufficientSecurity | A::IllegalParameter | A::DecodeError | A::UnsupportedExtension
        ),
        // Sin cifrados, versiones o grupos en común, o un servidor que no
        // habla TLS 1.2 ni 1.3.
        R::PeerIncompatible(_) => true,
        // Mensajes del acuerdo que rustls no acepta (servidores antiguos que
        // eligen lo que no se les ofreció o firman con algoritmos viejos).
        R::PeerMisbehaved(_) | R::InvalidMessage(_) | R::InappropriateHandshakeMessage { .. } => true,
        // Certificado ilegible o firmado con un algoritmo obsoleto (MD5,
        // SHA-1). Los de caducidad, autoridad o nombre son de verificación.
        #[allow(deprecated)]
        R::InvalidCertificate(
            C::BadEncoding | C::UnsupportedSignatureAlgorithm | C::UnsupportedSignatureAlgorithmContext { .. },
        ) => true,
        _ => false,
    }
}

/// Igual que [`es_negociacion`], a partir del texto del error de rustls
/// (tiberius solo conserva el texto).
pub fn texto_es_negociacion(texto: &str) -> bool {
    if let Some(alerta) = texto.split("received fatal alert: ").nth(1) {
        let alerta = alerta.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("");
        return ALERTAS_DE_NEGOCIACION.contains(&alerta);
    }
    texto.contains("peer is incompatible:")
        || texto.contains("peer misbehaved:")
        || texto.contains("received corrupt message")
        || texto.contains("received unexpected handshake message")
        || (texto.contains("invalid peer certificate:")
            && (texto.contains("BadEncoding") || texto.contains("UnsupportedSignatureAlgorithm")))
}

/// Fallo de negociación dentro de un error de E/S (sqlx entrega el error de
/// rustls envuelto en un `io::Error` de clase `InvalidData`).
pub fn negociacion_en_io(e: &std::io::Error) -> bool {
    if e.kind() != std::io::ErrorKind::InvalidData {
        return false;
    }
    match e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()) {
        Some(r) => es_negociacion(r),
        None => texto_es_negociacion(&e.to_string()),
    }
}

/// ¿El fallo es de no llegar al servidor? Conexión rechazada, red o host
/// inalcanzables, nombre que no se resuelve o sin respuesta a tiempo. (No
/// cuenta «no existe»: también lo da un archivo de certificado que falta.)
pub fn es_inalcanzable(e: &std::io::Error) -> bool {
    use std::io::ErrorKind as K;
    matches!(
        e.kind(),
        K::ConnectionRefused | K::HostUnreachable | K::NetworkUnreachable | K::AddrNotAvailable | K::TimedOut
    ) || texto_de_dns(&e.to_string())
}

/// Fallo al resolver el nombre (`getaddrinfo`), que std entrega sin clase
/// propia.
fn texto_de_dns(t: &str) -> bool {
    t.contains("failed to lookup address") || t.contains("Name or service not known") || t.contains("No address associated")
}

/// Error de E/S del transporte a error del motor.
pub fn error_io(e: std::io::Error) -> Error {
    if es_inalcanzable(&e) { Error::Inalcanzable(e.to_string()) } else { Error::Conexion(e.to_string()) }
}

/// Conecta con la reserva del modo «preferido». `intentar(false)` conecta
/// con el modo TLS del perfil y `intentar(true)`, sin TLS. Devuelve la
/// conexión y si ha ido sin cifrar por la reserva.
///
/// Solo se reintenta en [`ModoTls::Preferido`] y solo tras un
/// [`Error::NegociacionTls`]; cualquier otro error (contraseña, red, base
/// inexistente, certificado) se devuelve tal cual.
pub async fn con_reserva<T, F, Fut>(modo: ModoTls, mut intentar: F) -> Result<(T, bool)>
where
    F: FnMut(bool) -> Fut,
    Fut: Future<Output = Result<T>>,
{
    match intentar(false).await {
        Ok(c) => Ok((c, false)),
        Err(Error::NegociacionTls { .. }) if modo == ModoTls::Preferido => Ok((intentar(true).await?, true)),
        Err(e) => Err(e),
    }
}

/// Mensaje para el usuario de un [`Error::NegociacionTls`], con el detalle
/// técnico al final. Con `inicio_siempre_cifrado` (SQL Server) no se
/// propone ir sin cifrar, que no lo evitaría.
pub fn explicar_negociacion(inicio_siempre_cifrado: bool, detalle: &str) -> String {
    let opciones = if inicio_siempre_cifrado {
        "• Actualizar el servidor o activar en él TLS 1.2 (en SQL Server 2008 a 2014 hace falta la actualización que lo añade, y en Windows, \
         habilitarlo en el sistema).\n\
         • En SQL Server el inicio de sesión va siempre cifrado, así que elegir «Sin cifrar» no lo evita."
    } else {
        "• Actualizar el servidor o configurar en él TLS 1.2 o 1.3 con cifrados modernos (AES-GCM o ChaCha20).\n\
         • Si la red es de confianza, elegir en «Cifrado (TLS)» de la conexión «Cifrar si el servidor puede» (modo preferido: se \
         conecta sin cifrar y se avisa) o «Sin cifrar»."
    };
    format!(
        "El servidor ha respondido, pero no se ha podido acordar el cifrado de la conexión (TLS). Probablemente solo admite TLS antiguo \
         (TLS 1.0 o 1.1, o cifrados obsoletos), que DBcontroler rechaza por seguridad.\n\n\
         Opciones:\n{opciones}\n\n\
         Detalle técnico: {detalle}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{AlertDescription, CertificateError, Error as R, PeerIncompatible};

    #[test]
    fn alertas_y_incompatibilidades_son_de_negociacion() {
        assert!(es_negociacion(&R::AlertReceived(AlertDescription::HandshakeFailure)));
        assert!(es_negociacion(&R::AlertReceived(AlertDescription::ProtocolVersion)));
        assert!(es_negociacion(&R::AlertReceived(AlertDescription::InsufficientSecurity)));
        assert!(es_negociacion(&R::PeerIncompatible(PeerIncompatible::NoCipherSuitesInCommon)));
        assert!(es_negociacion(&R::PeerIncompatible(PeerIncompatible::ServerDoesNotSupportTls12Or13)));
        assert!(es_negociacion(&R::InvalidCertificate(CertificateError::BadEncoding)));
    }

    #[test]
    fn verificacion_y_certificados_del_cliente_no_son_de_negociacion() {
        assert!(!es_negociacion(&R::InvalidCertificate(CertificateError::UnknownIssuer)));
        assert!(!es_negociacion(&R::InvalidCertificate(CertificateError::NotValidForName)));
        assert!(!es_negociacion(&R::InvalidCertificate(CertificateError::Expired)));
        assert!(!es_negociacion(&R::AlertReceived(AlertDescription::BadCertificate)));
        assert!(!es_negociacion(&R::AlertReceived(AlertDescription::UnknownCA)));
        assert!(!es_negociacion(&R::AlertReceived(AlertDescription::AccessDenied)));
        assert!(!es_negociacion(&R::NoCertificatesPresented));
        assert!(!es_negociacion(&R::General("x".into())));
    }

    #[test]
    fn texto_de_rustls() {
        // El texto que muestran rustls, sqlx y tiberius.
        for e in [
            R::AlertReceived(AlertDescription::HandshakeFailure),
            R::AlertReceived(AlertDescription::ProtocolVersion),
            R::PeerIncompatible(PeerIncompatible::NoCipherSuitesInCommon),
            R::InvalidCertificate(CertificateError::BadEncoding),
        ] {
            assert!(texto_es_negociacion(&e.to_string()), "{e}");
        }
        for e in [
            R::AlertReceived(AlertDescription::BadCertificate),
            R::InvalidCertificate(CertificateError::UnknownIssuer),
            R::InvalidCertificate(CertificateError::NotValidForName),
        ] {
            assert!(!texto_es_negociacion(&e.to_string()), "{e}");
        }
        assert!(texto_es_negociacion("received fatal alert: HandshakeFailure"));
        assert!(!texto_es_negociacion("Connection refused (os error 111)"));
        assert!(!texto_es_negociacion("password authentication failed for user \"prueba\""));
    }

    #[test]
    fn io_envuelto() {
        use std::io::{Error as Io, ErrorKind as K};
        assert!(negociacion_en_io(&Io::new(K::InvalidData, R::AlertReceived(AlertDescription::HandshakeFailure))));
        assert!(!negociacion_en_io(&Io::new(K::InvalidData, R::InvalidCertificate(CertificateError::UnknownIssuer))));
        // Mismo texto, pero no es un fallo de datos del acuerdo.
        assert!(!negociacion_en_io(&Io::new(K::ConnectionReset, "received fatal alert: HandshakeFailure")));
        assert!(!negociacion_en_io(&Io::from(K::UnexpectedEof)));
        assert!(!negociacion_en_io(&Io::from(K::ConnectionRefused)));
    }

    #[test]
    fn inalcanzable() {
        use std::io::{Error as Io, ErrorKind as K};
        assert!(es_inalcanzable(&Io::from(K::ConnectionRefused)));
        assert!(es_inalcanzable(&Io::from(K::TimedOut)));
        assert!(es_inalcanzable(&Io::from(K::HostUnreachable)));
        assert!(es_inalcanzable(&Io::other("failed to lookup address information: Name or service not known")));
        assert!(!es_inalcanzable(&Io::from(K::ConnectionReset)));
        assert!(!es_inalcanzable(&Io::from(K::UnexpectedEof)));
        assert!(!es_inalcanzable(&Io::from(K::NotFound)));
        assert!(!es_inalcanzable(&Io::new(K::InvalidData, R::AlertReceived(AlertDescription::HandshakeFailure))));
        assert!(matches!(error_io(Io::from(K::ConnectionRefused)), Error::Inalcanzable(_)));
        assert!(matches!(error_io(Io::from(K::BrokenPipe)), Error::Conexion(_)));
    }

    fn negociacion() -> Error {
        Error::NegociacionTls { detalle: "received fatal alert: HandshakeFailure".into(), inicio_siempre_cifrado: false }
    }

    /// Ejecuta `con_reserva` con una secuencia de resultados y devuelve el
    /// resultado y los intentos (`true` = sin TLS).
    fn reserva(modo: ModoTls, mut resultados: Vec<Result<u8>>) -> (Result<(u8, bool)>, Vec<bool>) {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut intentos = Vec::new();
        resultados.reverse();
        let r = rt.block_on(con_reserva(modo, |sin_tls| {
            intentos.push(sin_tls);
            let r = resultados.pop().expect("demasiados intentos");
            async move { r }
        }));
        (r, intentos)
    }

    #[test]
    fn reserva_solo_en_preferido_y_solo_por_negociacion() {
        // Preferido: un reintento sin TLS.
        let (r, i) = reserva(ModoTls::Preferido, vec![Err(negociacion()), Ok(7)]);
        assert_eq!(r.unwrap(), (7, true));
        assert_eq!(i, [false, true]);
        // Cifrada a la primera.
        let (r, i) = reserva(ModoTls::Preferido, vec![Ok(7)]);
        assert_eq!(r.unwrap(), (7, false));
        assert_eq!(i, [false]);
        // Los modos que exigen cifrado no reintentan nunca.
        for modo in [ModoTls::Requerido, ModoTls::VerificarCa, ModoTls::VerificarTodo] {
            let (r, i) = reserva(modo, vec![Err(negociacion())]);
            assert!(matches!(r, Err(Error::NegociacionTls { .. })));
            assert_eq!(i, [false]);
        }
        // Otros errores no reintentan: contraseña, red, certificado.
        for e in [
            Error::Autenticacion("Access denied".into()),
            Error::Inalcanzable("Connection refused".into()),
            Error::Conexion("Connection reset".into()),
            Error::Tls("invalid peer certificate: UnknownIssuer".into()),
            Error::TiempoAgotado(5),
        ] {
            let (r, i) = reserva(ModoTls::Preferido, vec![Err(e)]);
            assert!(r.is_err());
            assert_eq!(i, [false]);
        }
        // Solo una vez: si sin TLS también falla, se devuelve ese error.
        let (r, i) = reserva(ModoTls::Preferido, vec![Err(negociacion()), Err(Error::Autenticacion("no".into()))]);
        assert!(matches!(r, Err(Error::Autenticacion(_))));
        assert_eq!(i, [false, true]);
    }

    #[test]
    fn mensaje() {
        let m = explicar_negociacion(false, "received fatal alert: HandshakeFailure");
        assert!(m.starts_with("El servidor ha respondido, pero no se ha podido acordar el cifrado"));
        assert!(m.contains("TLS 1.0 o 1.1"));
        assert!(m.contains("«Cifrar si el servidor puede»"));
        assert!(m.contains("«Sin cifrar»"));
        assert!(m.ends_with("Detalle técnico: received fatal alert: HandshakeFailure"));
        assert!(!m.contains("llegar al servidor"));
        let s = explicar_negociacion(true, "x");
        assert!(s.contains("siempre cifrado"));
    }
}
