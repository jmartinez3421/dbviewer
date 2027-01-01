# Resultados de la fase 0

## Prueba de la tabla

`spikes/grid`, tabla de GPUI Kit 1.2.0 sobre GPUI 0.3.0, con un millón de filas y 100 columnas sintéticas. Ventana con 28 filas y unas 13 columnas visibles.

### Linux virtual, 4 núcleos, sin GPU (2027-01-01)

Trabajo de CPU por fotograma en el hilo principal. 300 fotogramas por caso, tras 30 de calentamiento.

| Caso | p50 | p99 | p99 maquetando los textos enteros |
| --- | --- | --- | --- |
| Vertical, 40 px por fotograma | 4,38 ms | 5,12 ms | 6,85 ms |
| Saltos de unas 600 filas por fotograma | 7,92 ms | 9,97 ms | 25,05 ms |
| Horizontal | 4,12 ms | 5,27 ms | 11,46 ms |
| Diagonal | 4,15 ms | 5,17 ms | 12,84 ms |

El intervalo entre fotogramas (unos 48 ms) no es representativo: aquí se dibuja por software. **Falta medir en un Mac**, que es donde se decide la puerta de salida.

### Conclusiones provisionales

1. El desplazamiento normal cumple el objetivo de 8 ms de trabajo propio. Los saltos continuos de página completa lo superan en el percentil 99, aunque quedan por debajo de 16,7 ms.
2. Hay que recortar los textos a lo visible antes de maquetarlos. Con 32 caracteres, el peor caso baja de 25 a 10 ms.
3. GPUI guarda posiciones en `f32`. Cerca del final de un millón de filas, 20 pasos de 1 px avanzan 2 px en total: el desplazamiento fino casi se detiene. La tabla definitiva necesita posicionarse por tramos de filas en lugar de por píxeles absolutos.
