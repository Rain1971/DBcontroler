//! Nombres y descripciones de las comprobaciones de la validación (para
//! Ajustes, donde se pueden desactivar una a una).

use dbcontroler_motor::sql::validacion::{CodigoDiagnostico, Severidad};

/// Código, nombre corto y descripción.
pub const CODIGOS: [(CodigoDiagnostico, &str, &str); 14] = [
    (CodigoDiagnostico::Sintaxis, "Errores de sintaxis", "Paréntesis sin cerrar, palabras mal escritas…"),
    (CodigoDiagnostico::UpdateSinWhere, "UPDATE sin WHERE", "Cambiaría todas las filas de la tabla."),
    (CodigoDiagnostico::DeleteSinWhere, "DELETE sin WHERE", "Borraría todas las filas de la tabla."),
    (CodigoDiagnostico::Destructiva, "Sentencias destructivas", "DROP, TRUNCATE y ALTER … DROP."),
    (CodigoDiagnostico::SelectAsteriscoGrande, "SELECT * en tablas grandes", "Sin LIMIT puede traer millones de filas."),
    (CodigoDiagnostico::ProductoCartesiano, "Tablas sin unir", "Cada fila de una tabla se combinaría con todas las de la otra."),
    (CodigoDiagnostico::TablaInexistente, "Tablas inexistentes", "Nombres que no están en el catálogo."),
    (CodigoDiagnostico::ColumnaInexistente, "Columnas inexistentes", "Con sugerencia del nombre parecido."),
    (CodigoDiagnostico::ColumnaAmbigua, "Columnas ambiguas", "El mismo nombre en varias tablas de la consulta."),
    (CodigoDiagnostico::IgualNulo, "= NULL", "Nunca es cierto: hay que usar IS NULL."),
    (CodigoDiagnostico::FaltaEnGroupBy, "GROUP BY incompleto", "Columnas que no están agrupadas ni agregadas."),
    (CodigoDiagnostico::NotInConNulos, "NOT IN con nulos", "Puede no devolver ninguna fila."),
    (CodigoDiagnostico::LikeSinIndice, "LIKE con comodín delante", "No puede aprovechar los índices."),
    (CodigoDiagnostico::OrdenInnecesario, "ORDER BY innecesario", "En subconsultas sin LIMIT no sirve."),
];

/// Nombre estable de un código (el que se guarda en las preferencias).
pub fn nombre_codigo(c: CodigoDiagnostico) -> &'static str {
    match c {
        CodigoDiagnostico::Sintaxis => "sintaxis",
        CodigoDiagnostico::UpdateSinWhere => "update_sin_where",
        CodigoDiagnostico::DeleteSinWhere => "delete_sin_where",
        CodigoDiagnostico::Destructiva => "destructiva",
        CodigoDiagnostico::SelectAsteriscoGrande => "select_asterisco_grande",
        CodigoDiagnostico::ProductoCartesiano => "producto_cartesiano",
        CodigoDiagnostico::TablaInexistente => "tabla_inexistente",
        CodigoDiagnostico::ColumnaInexistente => "columna_inexistente",
        CodigoDiagnostico::ColumnaAmbigua => "columna_ambigua",
        CodigoDiagnostico::IgualNulo => "igual_nulo",
        CodigoDiagnostico::FaltaEnGroupBy => "falta_en_group_by",
        CodigoDiagnostico::NotInConNulos => "not_in_con_nulos",
        CodigoDiagnostico::LikeSinIndice => "like_sin_indice",
        CodigoDiagnostico::OrdenInnecesario => "orden_innecesario",
        #[allow(unreachable_patterns)]
        _ => "otro",
    }
}

/// Clase CSS e icono de una severidad.
pub fn estilo_severidad(s: Severidad) -> (&'static str, &'static str) {
    match s {
        Severidad::Consejo => ("consejo", "dialog-information-symbolic"),
        Severidad::Aviso => ("aviso", "dialog-warning-symbolic"),
        Severidad::Error => ("error", "dialog-error-symbolic"),
        Severidad::Peligro => ("peligro", "process-stop-symbolic"),
        #[allow(unreachable_patterns)]
        _ => ("aviso", "dialog-warning-symbolic"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nombres_unicos() {
        let mut n: Vec<&str> = CODIGOS.iter().map(|(c, _, _)| nombre_codigo(*c)).collect();
        n.sort();
        n.dedup();
        assert_eq!(n.len(), CODIGOS.len());
    }
}
