//! Resultados en memoria para la cuadrícula virtualizada.
//!
//! La cuadrícula (un `GtkColumnView` con un `GListModel` propio que solo
//! crea objetos para las filas visibles) lee de aquí por índice. Ordenar y
//! filtrar en memoria no mueve filas: se calcula una permutación
//! ([`TablaResultados::vista`]) de `u32`, así que con millones de filas
//! solo cuesta 4 bytes por fila.
//!
//! Memoria aproximada: 40 bytes por celda más el contenido de los textos.
//! Por encima de `limite_memoria` la interfaz deja de pedir filas y ofrece
//! «Exportar el resultado completo» (que va en streaming a un archivo sin
//! pasar por aquí).

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::valor::{Columna, Fila, Valor};

/// Criterio de orden en memoria.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrdenMemoria {
    pub columna: usize,
    pub descendente: bool,
}

/// Filtro rápido en memoria (la caja de búsqueda de la cuadrícula).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FiltroMemoria {
    /// Texto en cualquier columna (sin distinguir mayúsculas ni tildes).
    Texto(String),
    /// Texto en una columna.
    TextoEn { columna: usize, texto: String },
    /// Valor exacto («Filtrar por este valor» del menú de la celda).
    Igual { columna: usize, valor: Valor },
    EsNulo { columna: usize, negado: bool },
}

/// Conjunto de resultados acumulado.
#[derive(Debug, Clone)]
pub struct TablaResultados {
    pub columnas: Arc<[Columna]>,
    filas: Vec<Fila>,
    /// Permutación activa (`None` = orden de llegada, sin filtro).
    vista: Option<Vec<u32>>,
    /// El servidor tiene más filas (cupo agotado o cerrado).
    pub incompleta: bool,
    /// Bytes estimados en memoria.
    bytes: usize,
}

impl TablaResultados {
    pub fn new(columnas: Arc<[Columna]>) -> Self {
        TablaResultados { columnas, filas: Vec::new(), vista: None, incompleta: false, bytes: 0 }
    }

    /// Añade un lote. Si hay vista (orden o filtro), las filas nuevas se
    /// añaden al final de la vista hasta que se vuelva a ordenar.
    pub fn anadir(&mut self, filas: Vec<Fila>) {
        let inicio = self.filas.len() as u32;
        self.bytes += filas.iter().map(|f| tamano_fila(f)).sum::<usize>();
        self.filas.extend(filas);
        if let Some(v) = &mut self.vista {
            v.extend(inicio..self.filas.len() as u32);
        }
    }

    /// Filas visibles.
    pub fn len(&self) -> usize {
        self.vista.as_ref().map_or(self.filas.len(), Vec::len)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Filas recibidas (sin filtro).
    pub fn total(&self) -> usize {
        self.filas.len()
    }

    /// Fila visible `i`.
    pub fn fila(&self, i: usize) -> Option<&Fila> {
        match &self.vista {
            Some(v) => v.get(i).and_then(|&j| self.filas.get(j as usize)),
            None => self.filas.get(i),
        }
    }

    /// Índice original de la fila visible `i` (para editar).
    pub fn indice_original(&self, i: usize) -> Option<usize> {
        match &self.vista {
            Some(v) => v.get(i).map(|&j| j as usize),
            None => (i < self.filas.len()).then_some(i),
        }
    }

    /// Reemplaza una fila (tras guardar cambios).
    pub fn reemplazar(&mut self, original: usize, fila: Fila) {
        if let Some(f) = self.filas.get_mut(original) {
            *f = fila;
        }
    }

    /// Ordena y filtra en memoria (estable). Puede tardar con millones de
    /// filas: la interfaz lo llama en un hilo con una copia de `Arc`.
    pub fn aplicar_vista(&mut self, orden: &[OrdenMemoria], filtros: &[FiltroMemoria]) {
        if orden.is_empty() && filtros.is_empty() {
            self.vista = None;
            return;
        }
        // Los textos de los filtros se preparan una vez.
        let preparados: Vec<FiltroPreparado> = filtros.iter().map(FiltroPreparado::new).collect();
        let mut v: Vec<u32> = (0..self.filas.len() as u32)
            .filter(|&i| {
                let f = &self.filas[i as usize];
                preparados.iter().all(|p| p.cumple(f))
            })
            .collect();
        if !orden.is_empty() {
            v.sort_by(|&a, &b| {
                let (fa, fb) = (&self.filas[a as usize], &self.filas[b as usize]);
                for o in orden {
                    let (x, y) = match (fa.get(o.columna), fb.get(o.columna)) {
                        (Some(x), Some(y)) => (x, y),
                        _ => continue,
                    };
                    // NULL siempre al final, también en orden descendente.
                    let c = match (x.es_nulo(), y.es_nulo()) {
                        (true, true) => std::cmp::Ordering::Equal,
                        (true, false) => std::cmp::Ordering::Greater,
                        (false, true) => std::cmp::Ordering::Less,
                        _ if o.descendente => y.comparar(x),
                        _ => x.comparar(y),
                    };
                    if c != std::cmp::Ordering::Equal {
                        return c;
                    }
                }
                a.cmp(&b)
            });
        }
        self.vista = Some(v);
    }

    /// Quita orden y filtro.
    pub fn quitar_vista(&mut self) {
        self.vista = None;
    }

    pub fn bytes_estimados(&self) -> usize {
        self.bytes
    }
}

/// Filtro con el texto ya normalizado.
enum FiltroPreparado<'a> {
    Texto(String),
    TextoEn(usize, String),
    Igual(usize, &'a Valor),
    EsNulo(usize, bool),
}

impl<'a> FiltroPreparado<'a> {
    fn new(f: &'a FiltroMemoria) -> Self {
        match f {
            FiltroMemoria::Texto(t) => FiltroPreparado::Texto(normalizar(t)),
            FiltroMemoria::TextoEn { columna, texto } => FiltroPreparado::TextoEn(*columna, normalizar(texto)),
            FiltroMemoria::Igual { columna, valor } => FiltroPreparado::Igual(*columna, valor),
            FiltroMemoria::EsNulo { columna, negado } => FiltroPreparado::EsNulo(*columna, *negado),
        }
    }

    fn cumple(&self, fila: &Fila) -> bool {
        match self {
            FiltroPreparado::Texto(t) => t.is_empty() || fila.iter().any(|v| !v.es_nulo() && normalizar(&v.mostrar()).contains(t.as_str())),
            FiltroPreparado::TextoEn(c, t) => {
                fila.get(*c).is_some_and(|v| t.is_empty() || (!v.es_nulo() && normalizar(&v.mostrar()).contains(t.as_str())))
            }
            FiltroPreparado::Igual(c, valor) => {
                fila.get(*c).is_some_and(|v| v.comparar(valor) == std::cmp::Ordering::Equal)
            }
            FiltroPreparado::EsNulo(c, negado) => fila.get(*c).is_some_and(|v| v.es_nulo() != *negado),
        }
    }
}

/// Minúsculas y sin tildes, para buscar.
pub fn normalizar(t: &str) -> String {
    t.chars().map(crate::valor::plegar).collect()
}

fn tamano_fila(f: &Fila) -> usize {
    f.iter()
        .map(|v| {
            std::mem::size_of::<Valor>()
                + match v {
                    Valor::Texto(s) | Valor::Decimal(s) => s.len(),
                    Valor::Binario(b) => b.len(),
                    Valor::Recortado(r) => std::mem::size_of::<crate::valor::Recorte>() + r.inicio.len(),
                    Valor::Otro(o) => std::mem::size_of::<crate::valor::ValorOtro>() + o.tipo.len() + o.texto.len(),
                    _ => 0,
                }
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::valor::TipoLogico;

    #[test]
    fn acumula_filas() {
        let cols: Arc<[Columna]> = vec![Columna::simple("id", "int", TipoLogico::Entero)].into();
        let mut t = TablaResultados::new(cols);
        t.anadir(vec![vec![Valor::Entero(1)].into_boxed_slice(), vec![Valor::Entero(2)].into_boxed_slice()]);
        assert_eq!(t.len(), 2);
        assert_eq!(t.fila(1).unwrap()[0], Valor::Entero(2));
        assert_eq!(t.indice_original(1), Some(1));
        assert!(t.bytes_estimados() > 0);
    }

    fn fila(v: Vec<Valor>) -> Fila {
        v.into_boxed_slice()
    }

    #[test]
    fn ordena_y_filtra() {
        let cols: Arc<[Columna]> =
            vec![Columna::simple("id", "int", TipoLogico::Entero), Columna::simple("nombre", "text", TipoLogico::Texto)].into();
        let mut t = TablaResultados::new(cols);
        t.anadir(vec![
            fila(vec![Valor::Entero(3), Valor::Texto("Árbol".into())]),
            fila(vec![Valor::Entero(1), Valor::Nulo]),
            fila(vec![Valor::Entero(2), Valor::Texto("casa".into())]),
            fila(vec![Valor::Entero(10), Valor::Texto("arbusto".into())]),
        ]);
        t.aplicar_vista(&[OrdenMemoria { columna: 1, descendente: true }], &[]);
        let ids: Vec<_> = (0..t.len()).map(|i| t.fila(i).unwrap()[0].clone()).collect();
        // «casa» > «arbusto» > «Árbol» sin distinguir mayúsculas ni tildes;
        // NULL al final.
        assert_eq!(ids, vec![Valor::Entero(2), Valor::Entero(10), Valor::Entero(3), Valor::Entero(1)]);
        t.aplicar_vista(&[OrdenMemoria { columna: 0, descendente: false }], &[FiltroMemoria::Texto("arb".into())]);
        assert_eq!(t.len(), 2);
        assert_eq!(t.fila(0).unwrap()[0], Valor::Entero(3));
        assert_eq!(t.indice_original(1), Some(3));
        t.aplicar_vista(&[], &[FiltroMemoria::EsNulo { columna: 1, negado: false }]);
        assert_eq!(t.len(), 1);
        t.aplicar_vista(&[], &[FiltroMemoria::Igual { columna: 0, valor: Valor::Entero(10) }]);
        assert_eq!(t.indice_original(0), Some(3));
        t.anadir(vec![fila(vec![Valor::Entero(11), Valor::Nulo])]);
        assert_eq!(t.len(), 2);
        t.quitar_vista();
        assert_eq!(t.len(), 5);
    }
}
