//! Acciones de la ventana con sus atajos de teclado (se pueden cambiar en
//! Ajustes; los cambios se guardan en `interfaz.toml`, sección `[atajos]`).

use gtk4 as gtk;
use gtk4::gdk;

/// Nombre interno, descripción y atajo por defecto (formato de GTK).
pub const ACCIONES: [(&str, &str, &str); 28] = [
    ("ejecutar", "Ejecutar la sentencia del cursor o la selección", "<Control>Return"),
    ("ejecutar-script", "Ejecutar el script entero", "<Control><Shift>Return"),
    ("cancelar", "Cancelar la ejecución", "<Control>period"),
    ("plan", "Plan de ejecución", "<Control><Shift>e"),
    ("plan-analizar", "Plan de ejecución con ANALYZE", "<Control><Alt>e"),
    ("explicar", "Explicar la consulta en español", "<Control>e"),
    ("autocompletar", "Autocompletar", "<Control>space"),
    ("formatear", "Formatear el SQL", "<Control><Shift>f"),
    ("comentar", "Comentar o descomentar líneas", "<Control>slash"),
    ("buscar", "Búsqueda global de objetos, scripts e historial", "<Control>k"),
    ("nueva-consulta", "Pestaña de editor nueva", "<Control>t"),
    ("cerrar-pestana", "Cerrar la pestaña", "<Control>w"),
    ("guardar", "Guardar el script o los cambios", "<Control>s"),
    ("nueva-conexion", "Conexión nueva", "<Control><Shift>n"),
    ("navegador", "Mostrar u ocultar el navegador", "<Control>b"),
    ("panel-inferior", "Mostrar u ocultar el panel inferior", "<Control>j"),
    ("historial", "Historial de consultas", "<Control>h"),
    ("refrescar", "Refrescar el árbol o los datos", "F5"),
    ("confirmar", "Confirmar la transacción", "<Alt><Shift>c"),
    ("deshacer", "Deshacer la transacción", "<Alt><Shift>r"),
    ("constructor", "Constructor visual de consultas", "<Control><Shift>b"),
    ("asistente", "Asistente «¿Qué quieres consultar?»", "<Control><Shift>a"),
    ("diagrama", "Diagrama de relaciones", "<Control><Shift>d"),
    // Sin atajo de serie (Ctrl+Mayús+U es la entrada de Unicode de GTK); se
    // le puede poner uno en Ajustes.
    ("usuarios", "Usuarios y permisos de la conexión", ""),
    ("graficos", "Gráfico del resultado", "<Control><Shift>g"),
    ("inicio", "Volver al inicio", "<Alt>Home"),
    ("ajustes", "Ajustes", "<Control>comma"),
    ("ayuda-atajos", "Lista de atajos", "<Control>question"),
];

/// Acciones que el editor atiende antes que el propio campo de texto
/// (si no, GtkTextView se quedaría con Ctrl+Intro o Ctrl+Espacio).
pub const DEL_EDITOR: [&str; 10] =
    ["ejecutar", "ejecutar-script", "cancelar", "plan", "plan-analizar", "explicar", "autocompletar", "formatear", "comentar", "guardar"];

/// Atajo efectivo de una acción.
pub fn atajo(propios: &std::collections::BTreeMap<String, String>, accion: &str) -> String {
    propios
        .get(accion)
        .cloned()
        .or_else(|| ACCIONES.iter().find(|(n, _, _)| *n == accion).map(|(_, _, a)| a.to_string()))
        .unwrap_or_default()
}

/// ¿El atajo es válido para GTK?
pub fn valido(atajo: &str) -> bool {
    atajo.is_empty() || gtk::accelerator_parse(atajo).is_some()
}

/// ¿La tecla pulsada corresponde al atajo?
pub fn coincide(atajo: &str, tecla: gdk::Key, modificadores: gdk::ModifierType) -> bool {
    let Some((k, m)) = gtk::accelerator_parse(atajo) else { return false };
    coincide_con(k, m, tecla, modificadores)
}

/// Comparación de [`coincide`] con el atajo ya interpretado.
fn coincide_con(k: gdk::Key, m: gdk::ModifierType, tecla: gdk::Key, modificadores: gdk::ModifierType) -> bool {
    let mascara = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK;
    let mut pulsados = modificadores & mascara;
    let tecla = tecla.to_lower();
    // Un signo que en el teclado necesita Mayúsculas («/» es Mayús+7 en el
    // teclado español) llega con SHIFT aunque el atajo no lo lleve: si la
    // tecla no es una letra, esa Mayúscula ya la ha consumido el signo.
    let es_letra = tecla.to_upper() != tecla.to_lower();
    if !m.contains(gdk::ModifierType::SHIFT_MASK) && !es_letra {
        pulsados.remove(gdk::ModifierType::SHIFT_MASK);
    }
    (tecla == k.to_lower() || (k == gdk::Key::Return && tecla == gdk::Key::KP_Enter)) && pulsados == (m & mascara)
}

/// Atajo legible: «Ctrl+Mayús+Intro».
pub fn legible(atajo: &str) -> String {
    match gtk::accelerator_parse(atajo) {
        Some((k, m)) => gtk::accelerator_get_label(k, m).to_string(),
        None => atajo.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atajos_con_signos_que_llevan_mayusculas() {
        use gdk::ModifierType as M;
        // Teclado español: «/» llega como Ctrl+Mayús+slash.
        let (barra, c) = (gdk::Key::slash, gdk::Key::c);
        assert!(coincide_con(barra, M::CONTROL_MASK, gdk::Key::slash, M::CONTROL_MASK | M::SHIFT_MASK));
        assert!(coincide_con(barra, M::CONTROL_MASK, gdk::Key::slash, M::CONTROL_MASK));
        // Con letras, la Mayúscula sí cuenta.
        assert!(!coincide_con(c, M::CONTROL_MASK, gdk::Key::C, M::CONTROL_MASK | M::SHIFT_MASK));
        assert!(coincide_con(c, M::CONTROL_MASK | M::SHIFT_MASK, gdk::Key::C, M::CONTROL_MASK | M::SHIFT_MASK));
    }

    #[test]
    fn nombres_unicos_y_editor_incluido() {
        let mut n: Vec<&str> = ACCIONES.iter().map(|(a, _, _)| *a).collect();
        n.sort();
        n.dedup();
        assert_eq!(n.len(), ACCIONES.len());
        for e in DEL_EDITOR {
            assert!(ACCIONES.iter().any(|(a, _, _)| *a == e), "{e}");
        }
    }

    #[test]
    fn atajos_propios() {
        let mut p = std::collections::BTreeMap::new();
        assert_eq!(atajo(&p, "ejecutar"), "<Control>Return");
        p.insert("ejecutar".to_string(), "F9".to_string());
        assert_eq!(atajo(&p, "ejecutar"), "F9");
        assert_eq!(atajo(&p, "no-existe"), "");
    }
}
