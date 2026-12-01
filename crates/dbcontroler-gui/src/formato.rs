//! Formato de números, tamaños y duraciones para la interfaz (en español:
//! punto de millares y coma decimal).

use std::time::Duration;

/// Número entero con separador de millares: `1234567` → `1.234.567`.
pub fn numero(n: u64) -> String {
    let s = n.to_string();
    let mut r = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            r.push('.');
        }
        r.push(c);
    }
    r
}

/// Número con decimales y coma decimal.
pub fn decimal(x: f64, decimales: usize) -> String {
    if !x.is_finite() {
        return "—".into();
    }
    let negativo = x < 0.0;
    let t = format!("{:.*}", decimales, x.abs());
    let (entera, frac) = match t.split_once('.') {
        Some((a, b)) => (a.to_string(), Some(b.to_string())),
        None => (t, None),
    };
    let mut r = String::new();
    if negativo {
        r.push('-');
    }
    r.push_str(&numero(entera.parse().unwrap_or(0)));
    if let Some(f) = frac {
        r.push(',');
        r.push_str(&f);
    }
    r
}

/// Cantidad aproximada compacta: `2.500.000` → `2,5 M`.
pub fn compacto(n: f64) -> String {
    let a = n.abs();
    if a >= 1e9 {
        format!("{} mil M", decimal(n / 1e9, 1))
    } else if a >= 1e6 {
        format!("{} M", decimal(n / 1e6, 1))
    } else if a >= 1e4 {
        format!("{} mil", decimal(n / 1e3, 0))
    } else if a.fract() == 0.0 {
        numero(a as u64)
    } else {
        decimal(n, 1)
    }
}

/// Tamaño en bytes legible: `1536` → `1,5 KiB`.
pub fn tamano(bytes: u64) -> String {
    const UNIDADES: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNIDADES.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{bytes} B") } else { format!("{} {}", decimal(v, 1), UNIDADES[u]) }
}

/// Duración breve: `0,8 ms`, `12 ms`, `1,25 s`, `2 min 5 s`.
pub fn duracion(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 1.0 {
        format!("{} ms", decimal(ms, 2))
    } else if ms < 1000.0 {
        format!("{} ms", decimal(ms, 0))
    } else if ms < 60_000.0 {
        format!("{} s", decimal(ms / 1000.0, 2))
    } else {
        let s = d.as_secs();
        format!("{} min {} s", s / 60, s % 60)
    }
}

/// «1 fila», «2 filas»… con el número formateado.
pub fn plural(n: u64, singular: &str, plural: &str) -> String {
    if n == 1 { format!("1 {singular}") } else { format!("{} {plural}", numero(n)) }
}

/// Escapa un texto para usarlo en el marcado de Pango.
pub fn escapar(t: &str) -> String {
    gtk4::glib::markup_escape_text(t).to_string()
}

/// Recorta un texto a `max` caracteres con «…».
pub fn recortar(t: &str, max: usize) -> String {
    let una_linea: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if una_linea.chars().count() <= max {
        una_linea
    } else {
        let mut r: String = una_linea.chars().take(max.saturating_sub(1)).collect();
        r.push('…');
        r
    }
}

/// Convierte un desplazamiento en bytes de `texto` en desplazamiento en
/// caracteres (lo que usan los iteradores de GtkTextBuffer).
pub fn byte_a_caracter(texto: &str, byte: usize) -> usize {
    let mut b = byte.min(texto.len());
    while b > 0 && !texto.is_char_boundary(b) {
        b -= 1;
    }
    texto[..b].chars().count()
}

/// Lo contrario: desplazamiento en caracteres → bytes.
pub fn caracter_a_byte(texto: &str, caracter: usize) -> usize {
    texto.char_indices().nth(caracter).map(|(b, _)| b).unwrap_or(texto.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeros_en_espanol() {
        assert_eq!(numero(0), "0");
        assert_eq!(numero(999), "999");
        assert_eq!(numero(1000), "1.000");
        assert_eq!(numero(1234567), "1.234.567");
        assert_eq!(decimal(1234.5, 1), "1.234,5");
        assert_eq!(decimal(-0.25, 2), "-0,25");
        assert_eq!(compacto(2_500_000.0), "2,5 M");
        assert_eq!(tamano(1536), "1,5 KiB");
        assert_eq!(tamano(10), "10 B");
        assert_eq!(plural(1, "fila", "filas"), "1 fila");
        assert_eq!(plural(2000, "fila", "filas"), "2.000 filas");
    }

    #[test]
    fn duraciones() {
        assert_eq!(duracion(Duration::from_millis(12)), "12 ms");
        assert_eq!(duracion(Duration::from_millis(1250)), "1,25 s");
        assert_eq!(duracion(Duration::from_secs(125)), "2 min 5 s");
    }

    #[test]
    fn posiciones_utf8() {
        let t = "añadir ñu";
        assert_eq!(byte_a_caracter(t, 3), 2);
        assert_eq!(caracter_a_byte(t, 2), 3);
        assert_eq!(caracter_a_byte(t, 100), t.len());
        assert_eq!(recortar("SELECT   *\nFROM t", 20), "SELECT * FROM t");
        assert_eq!(recortar("abcdef", 4), "abc…");
    }
}
