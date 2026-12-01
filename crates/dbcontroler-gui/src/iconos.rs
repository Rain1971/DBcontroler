//! Iconos propios incluidos en el ejecutable: el de la aplicación y uno
//! por motor (insignias de color con las iniciales).

use gtk4 as gtk;
use gtk4::prelude::*;
use gtk4::{gdk, glib};

use dbcontroler_motor::Motor;

/// Icono de la aplicación (también el del `.desktop`).
pub const ICONO_APP: &[u8] = include_bytes!("../../../empaquetado/es.rafaelsalas.dbcontroler.svg");

const MYSQL: &[u8] = include_bytes!("iconos/mysql.svg");
const MARIADB: &[u8] = include_bytes!("iconos/mariadb.svg");
const POSTGRES: &[u8] = include_bytes!("iconos/postgres.svg");
const SQLITE: &[u8] = include_bytes!("iconos/sqlite.svg");
const SQLSERVER: &[u8] = include_bytes!("iconos/sqlserver.svg");

fn svg_motor(m: Motor) -> &'static [u8] {
    match m {
        Motor::MySql => MYSQL,
        Motor::MariaDb => MARIADB,
        Motor::Postgres => POSTGRES,
        Motor::Sqlite => SQLITE,
        Motor::SqlServer => SQLSERVER,
    }
}

fn imagen(bytes: &'static [u8], tamano: i32, reserva: &str) -> gtk::Image {
    let img = match gdk::Texture::from_bytes(&glib::Bytes::from_static(bytes)) {
        Ok(t) => gtk::Image::from_paintable(Some(&t)),
        Err(_) => gtk::Image::from_icon_name(reserva),
    };
    img.set_pixel_size(tamano);
    img
}

/// Insignia del motor.
pub fn motor(m: Motor, tamano: i32) -> gtk::Image {
    let i = imagen(svg_motor(m), tamano, "drive-harddisk-symbolic");
    i.set_tooltip_text(Some(m.nombre()));
    i
}

/// Logotipo de la aplicación.
pub fn logotipo(tamano: i32) -> gtk::Image {
    imagen(ICONO_APP, tamano, "drive-harddisk-symbolic")
}

/// Descripción breve de cada motor (para el asistente de conexión).
pub fn descripcion_motor(m: Motor) -> &'static str {
    match m {
        Motor::MySql => "Servidor MySQL 5.7 u 8",
        Motor::MariaDb => "Servidor MariaDB 10 u 11",
        Motor::Postgres => "Servidor PostgreSQL 12 o posterior",
        Motor::Sqlite => "Archivo local, sin servidor",
        Motor::SqlServer => "Microsoft SQL Server 2016 o posterior",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn los_iconos_son_svg() {
        for m in Motor::TODOS {
            let t = std::str::from_utf8(svg_motor(m)).expect("utf-8");
            assert!(t.starts_with("<svg"));
        }
        assert!(std::str::from_utf8(ICONO_APP).expect("utf-8").contains("<svg"));
    }
}
