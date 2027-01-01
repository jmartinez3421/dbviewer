# Resultados de la fase 0

## Prueba de la tabla

`spikes/grid`, tabla de GPUI Kit 1.2.0 sobre GPUI 0.3.0, con un millón de filas y 100 columnas sintéticas. Ventana con 28 filas y unas 13 columnas visibles.

### MacBook Pro M5 Pro, macOS 27.3, pantalla de 120 Hz (2027-01-01)

Peor valor de dos mediciones de 300 fotogramas por caso, con 30 filas visibles. La tercera columna maqueta los textos enteros y se midió una vez. Compilado con Rust 1.101.0 y ejecutado con batería.

| Caso | Dibujo, p99 | Intervalo, p99 | Dibujo con textos enteros, p99 |
| --- | --- | --- | --- |
| Vertical | 3,73 ms | 12,13 ms | 3,36 ms |
| Saltos de página | 4,23 ms | 8,69 ms | 5,70 ms |
| Horizontal | 3,81 ms | 9,39 ms | 5,38 ms |
| Diagonal | 3,72 ms | 8,65 ms | 5,06 ms |

**Cumple los dos umbrales de fluidez**: menos de 8 ms de trabajo propio y menos de 16,7 ms entre fotogramas en el percentil 99. El intervalo típico es de 8,33 ms, el ritmo de la pantalla. Hubo fotogramas tardíos aislados; el peor tardó 32,45 ms.

### Linux virtual, 4 núcleos, sin GPU (2027-01-01)

Trabajo de CPU por fotograma en el hilo principal. 300 fotogramas por caso, tras 30 de calentamiento.

| Caso | p50 | p99 | p99 maquetando los textos enteros |
| --- | --- | --- | --- |
| Vertical, 40 px por fotograma | 4,38 ms | 5,12 ms | 6,85 ms |
| Saltos de unas 600 filas por fotograma | 7,92 ms | 9,97 ms | 25,05 ms |
| Horizontal | 4,12 ms | 5,27 ms | 11,46 ms |
| Diagonal | 4,15 ms | 5,17 ms | 12,84 ms |

El intervalo entre fotogramas (unos 48 ms) no es representativo: aquí se dibuja por software.

### Conclusiones

1. Se mantiene GPUI Kit: la tabla es fluida a 120 Hz con un millón de filas y 100 columnas.
2. Conviene recortar los textos a lo visible antes de maquetarlos. En los saltos de página, el p99 baja de 5,70 a 4,23 ms en el Mac y de 25 a 10 ms en la máquina sin GPU.
3. GPUI guarda posiciones en `f32`. Cerca del final de un millón de filas, 20 pasos de 1 px avanzan 0 px en el Mac y 2 px en Linux: el desplazamiento fino se pierde. La tabla definitiva debe posicionarse por tramos de filas, no por píxeles absolutos.
4. Los datos son sintéticos y se generan al vuelo. Falta repetir la medición con el almacén de resultados real.

## Contratos y conector simulado

Los contratos están en `crates/dbv-core` y la suite de conformidad en `crates/dbv-driver-mock`. Los perfiles relacional y de documentos la superan, con y sin latencia. También se comprobó que la suite falla al introducir cinco defectos a propósito en el conector simulado.

### Diferencias con el documento de arquitectura

1. **No hay objeto de contexto.** Los plazos los pone quien llama y las ejecuciones se cancelan solo con `Canceller`. Así hay un único camino de cancelación.
2. **El flujo toma prestada la sesión.** El compilador impide ejecutar dos operaciones a la vez; no hace falta un estado «Ocupada» en el conector.
3. **Abandonar una lectura no pierde filas.** Es una obligación nueva de los conectores y la suite la comprueba.
4. **Los documentos llegan en una sola columna.** Las columnas de un conjunto no pueden cambiar a mitad de lectura, así que separar los campos será tarea de la vista.
5. **Aplazado.** El dialecto, el detalle de objetos y el DDL se definirán con el editor y el explorador, cuando haya quien los use.

## Almacén de resultados

`crates/dbv-core/src/results.rs` reparte la memoria y `crates/dbv-storage/src/spill.rs` guarda en disco las páginas menos usadas, cifradas y en archivos sin nombre que el sistema borra al cerrarlos. Se mide con `cargo run --release -p dbv-storage --example million -- [columnas]`.

Un millón de filas con valores mezclados, en la máquina Linux virtual de 4 núcleos (2027-01-01). Después se consultan 2 000 ventanas de 60 filas al azar.

| Medida | 20 columnas | 100 columnas |
| --- | --- | --- |
| Datos en total | 296 MB | 1 481 MB |
| Memoria máxima de las páginas | 64,0 MB | 63,7 MB |
| Memoria máxima de todo el proceso | 76 MB | 78 MB |
| Consultar una ventana, p99 | 0,0003 ms | 0,0005 ms |
| Traer una página de disco, p99 | 0,39 ms | 1,78 ms |
| Guardar una página de 500 filas, p99 | 0,27 ms | 1,30 ms |

**Cumple el umbral de memoria**: 64 MB o menos por resultado. La interfaz solo consulta ventanas, y una prueba comprueba que esa consulta no espera aunque el disco esté bloqueado. Falta medir en el Mac y con la tabla leyendo de este almacén.

Ordenar y filtrar llegarán con el MVP. Al agotarse los 2 GB de disco se conservan todas las filas recibidas y se avisa para dejar de leer.
