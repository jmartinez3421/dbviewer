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

## Conexión a PostgreSQL

`crates/dbv-driver-postgres` supera la suite común contra un PostgreSQL 16 real, con y sin TLS. Otras 15 pruebas cubren lo propio del motor. Necesitan un servidor local y se ejecutan con `cargo test -p dbv-driver-postgres -- --ignored`.

### Decisión: tokio-postgres en lugar de sqlx

| Necesidad | tokio-postgres 0.7.19 | sqlx 0.9.1 |
| --- | --- | --- |
| Cancelar sin cerrar la sesión | Sí | Guarda la clave necesaria, pero no ofrece la operación |
| Usar un canal ya abierto, para SSH y TLS propios | Sí | No se encontró una vía pública |
| Recibir cualquier tipo como texto | Sí, con el protocolo simple | Sí, con el protocolo simple |
| Estado de la transacción | No lo expone | Solo para uso interno |

La comparación con sqlx se hizo leyendo su código, no ejecutándolo.

### Cómo queda

1. **Todos los valores llegan como texto exacto.** La sentencia se prepara para conocer los tipos y se ejecuta con el protocolo simple. Los tipos de extensiones, compuestos y rangos llegan como los escribe el servidor, sin convertirlos en la consulta.
2. **El estado de la transacción sale del propio protocolo.** Un observador lee los límites de los mensajes al pasar. Así se detecta también un `BEGIN` escrito a mano.
3. **Una cancelación tardía no alcanza a la consulta siguiente.** PostgreSQL cancela lo que la conexión esté haciendo en ese momento, así que ninguna operación empieza con una cancelación en camino.
4. **Descartar un resultado a medias lo cancela**, y fuera de una transacción deshace lo que esa sentencia hubiera escrito. Dentro de una transacción se espera a que termine, porque cancelar la invalidaría.
5. **El certificado del servidor se comprueba por defecto.** Supabase usa su propia autoridad: habrá que indicar su archivo con `tls_ca`.

### Mediciones

Servidor local en la máquina Linux virtual (2027-01-01), con `cargo run --release -p dbv-driver-postgres --example million`.

| Medida | Resultado |
| --- | --- |
| Leer un millón de filas y 20 columnas (566 MB) | 2,6 s |
| Primera página | 2,6 ms |
| Memoria máxima del proceso, sin guardar las páginas | 13 MB |
| Cancelar, peor de 20 | 2,3 ms |

### Pendiente

- Probar contra un proyecto real de Supabase.
- `COPY` desde o hacia el cliente se rechaza. Si lleva un comentario delante, además se pierde la sesión.
- Tabla de origen de cada columna, necesaria para editar.
- Recortar los valores muy grandes: ahora cada fila se recibe entera en memoria.
- Los vectores llegan como texto, sin separar sus elementos.

## MySQL y túneles SSH

`crates/dbv-driver-mysql` supera la suite común contra un MySQL 8.0 real, sin TLS, con TLS y a través de SSH. Otras 12 pruebas cubren lo propio del motor. Los dos conectores comparten los túneles de `crates/dbv-transport`, probados contra un servidor OpenSSH.

### Cómo queda

1. **Cada operación de MySQL corre en su propia tarea.** mysql_async no tolera que se abandone una lectura a medias; la tarea se queda con la conexión y la devuelve al terminar. También forma las páginas: pasar las filas de un hilo a otro duplicaba el tiempo de lectura.
2. **Cancelar usa `KILL QUERY` desde otra conexión.** La sesión sigue viva y la transacción abierta se conserva. Como en PostgreSQL, ninguna operación empieza con una cancelación en camino.
3. **Empezar una transacción con otra abierta es un error.** MySQL confirmaría la primera sin avisar.
4. **Los avisos del servidor se muestran tras cada sentencia**, hasta 20.
5. **Un túnel sirve a la sesión y a sus cancelaciones.** tokio-postgres usa el canal directamente. mysql_async necesita un puerto local, que admite una sola conexión y solo desde la propia máquina.
6. **Un servidor SSH desconocido, o cuya clave haya cambiado, se rechaza** según `~/.ssh/known_hosts`. El mensaje incluye la huella para que la interfaz pueda preguntar.

mysql_async se conecta por defecto al MySQL de la propia máquina cuando la dirección es local. Con un túnel sería el servidor equivocado, así que está desactivado.

### Cambios en los contratos

- `Target` incluye un túnel opcional y los conectores reciben `Credentials`, con el secreto de la base de datos y el del túnel.
- El reparto de filas en páginas está en `dbv-core` (`Pager`), porque ambos conectores lo necesitan.

### Mediciones

Servidor local en la máquina Linux virtual (2027-01-01), con `cargo run --release -p dbv-driver-mysql --example million`.

| Medida | Resultado |
| --- | --- |
| Leer un millón de filas y 20 columnas (505 MB) | 3,4 s |
| Primera página | 2,4 ms |
| Memoria máxima del proceso, sin guardar las páginas | 13 MB |
| Cancelar, peor de 20 | 1,6 ms |

El cliente oficial `mysql` tarda 3,2 s en la misma lectura.

### Pendiente

- Con `verify-full`, MySQL acepta las autoridades públicas habituales, no las del llavero de macOS. Las demás se indican con `tls_ca`.
- mysql_async permite varias sentencias en un mismo envío. Separarlas será tarea del editor.
- `~/.ssh/config`, los saltos entre varios servidores SSH y los certificados SSH.
- La autenticación SSH con contraseña no tiene prueba automática. El agente se probó a mano.

## Recorrido completo

Una pestaña va del botón de ejecutar a la tabla, pasando por el coordinador (`crates/dbv-app`), el conector y el almacén. Las pruebas de `crates/dbv-ui/tests` pulsan los botones y comprueban lo que se ve, con el conector simulado. Además se probó a mano en Linux con PostgreSQL y MySQL reales: leer, desplazarse, cancelar, ejecutar otra consulta y ver un error.

### Cómo queda

1. **Una tarea por pestaña es la única dueña de la sesión.** La interfaz le manda órdenes que nunca esperan y lee una instantánea del estado.
2. **Se lee hasta 1 000 filas por delante de lo visible** y ahí la lectura se detiene hasta que alguien se desplaza.
3. **Cancelar se ve en el acto.** Si el servidor no lo confirma en 5 segundos, se cierra la conexión y se avisa.
4. **Una conexión perdida se abre de nuevo con la siguiente consulta**, nunca repitiendo la anterior.
5. **Las filas visibles que pasaron a disco se recuperan solas.** Solo se atiende a la última posición, así que un desplazamiento rápido no acumula lecturas.

### Pendiente

- Ejecutar otra consulta con una lectura en pausa la descarta. Fuera de una transacción, eso deshace lo que esa sentencia hubiera escrito, por ejemplo un `update … returning` largo. Hay que avisar antes cuando la sentencia pueda escribir.
- Una lectura en pausa mantiene la consulta abierta en el servidor.
- Solo se muestra el primer resultado de cada ejecución.
- La tabla aún se posiciona por píxeles absolutos, con la pérdida de precisión descrita arriba.

## Medición final y decisión

`cargo run --release -p dbv-ui --example measure` abre la aplicación completa con el motor simulado, lee un millón de filas de 20 columnas sin dejar de desplazarse, recorre el resultado y cancela veinte veces.

### MacBook Pro M5 Pro, macOS 27.3, pantalla de 120 Hz (2027-01-01)

Peor valor de dos ejecuciones, con batería.

| Caso | Dibujo, p99 | Dibujo, máximo | Intervalo, p99 |
| --- | --- | --- | --- |
| Mientras llegan filas | 3,95 ms | 7,56 ms | 8,62 ms |
| Vertical | 4,74 ms | 6,29 ms | 8,93 ms |
| Saltos de página | 3,84 ms | 3,99 ms | 16,55 ms |
| Horizontal | 4,52 ms | 5,12 ms | 15,17 ms |
| Diagonal | 4,89 ms | 5,71 ms | 8,89 ms |

Hubo fotogramas tardíos aislados; el peor intervalo fue de 25,52 ms.

### Umbrales de la fase 0

| Umbral | Resultado | Cumple |
| --- | --- | --- |
| Intervalo entre fotogramas, p99 menor de 16,7 ms | 16,55 ms en el peor caso, 8,33 ms lo habitual | Sí, sin margen en los saltos de página |
| Trabajo propio por fotograma menor de 8 ms | 7,56 ms de dibujo como máximo | Sí |
| 64 MB o menos por resultado | 64 MB. Puede pasarse una página mientras se guarda en disco: se vio 64,2 MB | Sí |
| Cancelar se ve en menos de 100 ms | 8,45 ms | Sí |
| La sesión sirve después de cancelar | Suite común contra PostgreSQL y MySQL reales | Sí |
| El perfil de documentos no cambia el núcleo | La suite común lo ejecuta con el conector simulado | Sí |

El dibujo no incluye lo que tarda la ventana en recoger el estado nuevo antes de dibujar.

El proceso completo ocupa 260 MB como máximo en el Mac. En Linux la memoria se estabiliza durante la lectura y no sigue creciendo.

### Conclusiones

1. **Se mantienen Rust, GPUI Kit y los conectores elegidos.** No hace falta el plan B.
2. Los 16,5 s que tarda la lectura no miden el motor: se pide una página por fotograma. Exportar o leer el resultado entero no debe depender de la tabla.
3. Lo que queda pendiente en cada apartado de este documento pasa al MVP.
4. Falta medir en el Mac con un servidor real.
