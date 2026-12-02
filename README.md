# DBcontroler

Gestor de bases de datos de escritorio para Linux, escrito en Rust: una
alternativa a DBeaver Community más visual y más sencilla, con ayuda para
escribir consultas. Trabaja con **MySQL, MariaDB, PostgreSQL, SQLite y SQL
Server**. La interfaz es GTK 4 con un estilo de «cristal» translúcido que
aprovecha el desenfoque de Hyprland y se lee bien en GNOME, en tema claro u
oscuro.

![Pantalla de inicio](docs/capturas/inicio.png)

## Qué hace

### Conexiones

* Las conexiones aparecen como **tarjetas** con el icono del motor y el
  color del entorno: verde para desarrollo, amarillo para pruebas y rojo
  para producción. Arriba salen las recientes y debajo todas, agrupadas por
  carpeta.
* Un **asistente de conexión nueva** guía en cuatro pasos: motor, datos de
  conexión, seguridad (TLS, túnel SSH, solo lectura) y aspecto. Se puede
  pulsar «Probar conexión» en cualquier paso: enseña la versión del
  servidor y la latencia.
* **Importa las conexiones de DBeaver** desde su `data-sources.json`.
* Las contraseñas se guardan en el **llavero del sistema** (GNOME Keyring,
  KWallet o KeePassXC), nunca en archivos. Si no se guardan, se piden al
  conectar.

![Asistente de conexión nueva](docs/capturas/conexion.png)

#### Cifrado (TLS)

En el paso de seguridad se elige el cifrado de la conexión:

| Opción | Qué hace |
|---|---|
| Sin cifrar | Los datos viajan en claro. En SQL Server el inicio de sesión va cifrado igualmente. |
| Cifrar si el servidor puede (por defecto) | Cifra si el servidor ofrece TLS, sin comprobar el certificado. Si no lo ofrece, o solo ofrece un TLS antiguo, conecta sin cifrar y lo avisa. |
| Cifrar siempre | Exige TLS, sin comprobar el certificado. |
| Cifrar y verificar la autoridad | Exige TLS y comprueba que el certificado lo firma la autoridad indicada. |
| Cifrar y verificar autoridad y nombre | Además comprueba que el certificado es del servidor al que se conecta. |

DBcontroler solo acepta **TLS 1.2 y 1.3 con cifrados modernos** (AES-GCM y
ChaCha20). Con «Cifrar si el servidor puede», si un servidor MySQL,
MariaDB o PostgreSQL anuncia TLS pero solo ofrece TLS 1.0, 1.1 o cifrados
obsoletos, DBcontroler vuelve a intentarlo **una vez sin cifrar**, como
hacen otros clientes. Después lo avisa al conectar (en las conexiones de
producción, en rojo) y en la barra con el indicador «sin cifrar (el
servidor solo ofrece un cifrado antiguo)». «Probar conexión» también lo
dice. Si falla la contraseña, la red o el certificado, no se reintenta
nunca sin cifrar. Con las opciones que exigen cifrado tampoco.

### Navegador y búsqueda

* Panel lateral con el **árbol de objetos**: conexiones, bases, esquemas,
  tablas, vistas, rutinas y columnas, con las filas aproximadas y el tamaño.
  Su anchura se cambia arrastrando el borde que lo separa del área de
  trabajo y se recuerda.
* Tiene un filtro incremental y **menús contextuales**: ver los datos, la
  estructura o el DDL, diseñar la tabla, abrir un SELECT o el constructor,
  contar filas, exportar, importar, volcar a SQL, vaciar, borrar y copiar el
  nombre.
* **Ctrl+K** abre la búsqueda global de tablas, scripts y consultas del
  historial en todas las conexiones abiertas.
* Si arrastra una tabla al editor, se escribe su nombre; si la arrastra al
  constructor visual, se añade al lienzo.

### Editor SQL

* Editor con **pestañas** y resaltado por dialecto (GtkSourceView 5 si está
  instalado; si no, GtkTextView con resaltado propio).
* El **autocompletado** sale en una ventana de cristal y se basa en el
  esquema real. Propone tablas con alias, columnas, uniones completas por
  clave foránea, funciones con su firma y plantillas.
* **Avisos en línea** en español: UPDATE o DELETE sin WHERE, producto
  cartesiano, `= NULL`, columnas que no existen, GROUP BY incompleto… La
  mayoría traen un arreglo automático.
* **Ctrl+Intro** ejecuta la sentencia del cursor o la selección, y
  **Ctrl+Mayús+Intro** ejecuta el script entero. También hay botones para
  cancelar, formatear (**Ctrl+Mayús+F**) y comentar (**Ctrl+/**), y acceso
  al historial y a los scripts guardados.
* El **panel de ayuda** (Ctrl+E) explica la consulta paso a paso, en el
  orden en que la evalúa el motor, y traduce los errores del servidor con
  una sugerencia.

![Autocompletado](docs/capturas/autocompletado.png)

![Explicación de la consulta](docs/capturas/ayuda.png)

### Resultados

* Los resultados se ven en una **cuadrícula virtualizada** (GtkColumnView
  con un modelo perezoso) que aguanta millones de filas. Las filas llegan
  por lotes y se pueden pedir más.
* Permite ordenar por columna, filtrar y ver un valor completo (JSON
  formateado, texto largo). Se puede copiar como **TSV, CSV, JSON o
  INSERT** y exportar a CSV, JSON, JSON por líneas, Excel o INSERT.
* **Edición en línea** cuando el resultado sale de una tabla con clave:
  * Las celdas cambiadas se marcan en amarillo, las filas nuevas en verde y
    las borradas, tachadas en rojo.
  * «Revisar cambios» enseña el SQL exacto antes de guardar, y después se
    confirma o se deshace.
  * En las conexiones de **producción**, las operaciones que destruyen
    datos piden escribir el nombre del objeto, y el borde de la ventana se
    pone rojo.
* Hay una pestaña por conjunto de resultados, y la barra de estado muestra
  las filas, el tiempo y la conexión.

![Resultados](docs/capturas/resultados.png)

### Tablas

* Las pestañas **Datos, Columnas, Índices, Relaciones, Restricciones y DDL**
  muestran cada parte de la tabla.
* En la pestaña Datos se puede escribir un filtro WHERE, editar las filas y
  cargar más.
* El **diseñador de tablas** cambia columnas, tipos, nulos, valores por
  defecto y claves. Muestra el ALTER que se va a ejecutar, con avisos de
  pérdida de datos. En SQLite usa la receta de reconstrucción de la tabla.

![Datos de una tabla](docs/capturas/tabla.png)

### Diagrama de relaciones

Diagrama ER interactivo dibujado con cairo:

* Las tablas aparecen como tarjetas y las claves foráneas como líneas.
* Se pueden arrastrar las tarjetas, acercar con la rueda, buscar una
  tabla y redistribuir automáticamente por capas.
* Se exporta a **PNG o SVG**.

![Diagrama de relaciones](docs/capturas/diagrama.png)

### Constructor visual y asistente guiado

* **Constructor visual**: las tablas se arrastran a un lienzo y las uniones
  por clave foránea se crean solas. Si no hay clave foránea, se arrastra
  una columna sobre la columna de la otra tabla para unirlas. Pulsando el
  símbolo de la línea se elige el tipo: INNER, LEFT («todas las de A,
  tengan o no pareja en B»), RIGHT, FULL o CROSS.
  Se marcan las columnas y abajo se eligen alias, agregados, orden, filtros
  y límite. El **SQL se genera en vivo** y es editable: si se cambia a mano,
  el lienzo se actualiza.
  * **Subconsultas como cajas**: una caja puede ser un SELECT completo
    (tabla derivada). Se crea vacía con «Nueva subconsulta» o eligiendo
    cajas con Ctrl+clic en su título y pulsando «Agrupar en subconsulta».
    Fuera se ve como una tabla más, con las columnas que saca, y se une con
    las demás; las claves foráneas se siguen a través de ella. Con doble
    clic (o «Entrar») se edita dentro, con la ruta arriba para volver;
    dentro puede haber otras subconsultas. «Datos» ejecuta solo esa caja y
    «Deshacer» devuelve sus tablas al nivel de fuera cuando el resultado no
    cambia. Un SQL con subconsultas en FROM también se abre así.
  * **Índices a la vista**: cada columna marca si es clave primaria (PK),
    tiene un índice único (UQ), encabeza un índice (IX) o está en uno sin
    ser la primera (ix); el detalle sale al pasar el ratón. Las uniones sin
    índice en ningún lado se pintan discontinuas en rojo y se avisa de los
    filtros sobre tablas grandes que no pueden usar ningún índice.
* **«¿Qué quieres consultar?»** (Ctrl+Mayús+A): se escribe una frase como
  «cuántos pedidos por país del cliente con total mayor que 100, los 10
  primeros» y el asistente rellena un formulario por pasos:
  1. La tabla.
  2. Qué se quiere saber.
  3. Las condiciones.
  4. Cómo presentarlo.

  El SQL resultante se ejecuta allí mismo o se abre en el editor o en el
  constructor.

![Constructor visual](docs/capturas/constructor.png)

![Subconsulta como caja en el constructor](docs/capturas/subconsultas.png)

![Asistente guiado](docs/capturas/asistente.png)

### Plan de ejecución, gráficos y servidor

* **Plan de ejecución** visual, como diagrama o como árbol:
  * Lo costoso se colorea de verde a rojo.
  * Cada paso muestra las filas estimadas y reales.
  * Los avisos (escaneos completos, estimaciones muy erradas) salen en rojo.
  * Al pulsar un paso se ve su detalle, y también el plan original del
    servidor.
* **Gráficos rápidos** de barras, líneas o tarta a partir del resultado
  (Ctrl+Mayús+G), exportables a PNG.
* **Panel del servidor**: versión, usuario, base, tamaño, sesiones abiertas
  y las tablas más grandes.

![Plan de ejecución](docs/capturas/plan.png)

![Gráfico del resultado](docs/capturas/graficos.png)

![Panel del servidor](docs/capturas/servidor.png)

### Usuarios y permisos

En MySQL, MariaDB, PostgreSQL y SQL Server (SQLite no tiene usuarios). Se
abre desde el menú de la conexión en el navegador o desde el panel del
servidor.

* **Lista de cuentas**: usuarios y roles, con buscador. Las cuentas internas
  del servidor se ocultan salvo que se pidan. En MySQL y MariaDB cada
  cuenta va con su equipo (`ana@%`).
* **Datos**: nombre, equipo (MySQL y MariaDB), contraseña nueva y los
  atributos de cada motor, cada uno explicado:
  * MySQL y MariaDB: cuenta bloqueada y contraseña caducada.
  * PostgreSQL: iniciar sesión, superusuario, crear bases, crear roles,
    heredar, replicación y seguridad por filas.
  * SQL Server: inicio de sesión activo, política de contraseñas,
    caducidad y obligar a cambiarla.

  También el límite de conexiones y, en PostgreSQL, la fecha de validez.
  En SQL Server, el usuario en la base de trabajo.
* **Roles**: casillas con los roles de los que es miembro. En SQL Server,
  separados en roles de servidor y de la base.
* **Permisos**: una fila por ámbito (servidor, base, esquema, todas las
  tablas de un esquema, tabla, vista, secuencia o rutina) con una casilla
  por privilegio. Cada casilla pasa por concedido, con delegación
  (`WITH GRANT OPTION`) y, en SQL Server, denegado (`DENY`). Cada fila tiene
  atajos: solo lectura, lectura y escritura, todo y nada.
  «Añadir permisos sobre…» abre otra base, esquema u objeto.
* **Antes de aplicar** se ve el SQL que se va a ejecutar, con las
  contraseñas tapadas. En las conexiones de producción hay que escribir
  el nombre de la cuenta para confirmar. Al terminar se vuelve a leer la
  cuenta y se avisa si el servidor no ha dejado algo como se pidió.
* **Contraseñas**:
  * No se guardan en el historial: ahí aparecen como `'***'`.
  * En PostgreSQL se envían ya cifradas (verificador SCRAM-SHA-256, como
    `\password` de psql), para que no queden legibles en el registro del
    servidor.
* **Detalles de cada motor que se respetan**:
  * En MySQL y MariaDB, los `_` y `%` del nombre de una base se escapan
    para que el permiso no valga para otras bases con nombre parecido. La
    delegación es de todo el nivel y se cambia a la vez en toda la fila.
  * En PostgreSQL 16 y posteriores, quitar a alguien de un rol quita también
    la pertenencia que le dio otro rol.
  * En SQL Server, los permisos de servidor se dan desde `master`.

![Usuarios y permisos](docs/capturas/usuarios.png)

### Importar, exportar, volcar y restaurar

* **Importar** CSV, JSON o Excel a una tabla. Se ve una muestra con los
  tipos deducidos y la correspondencia de columnas (por nombre o por
  posición). Se puede elegir entre saltar o parar ante las filas con
  errores, y al final se muestra un informe.
* **Volcar** la estructura y los datos a un archivo SQL, y **restaurar**
  desde él. En producción, restaurar pide escribir el nombre de la
  conexión.
* Los trabajos largos se ven en una tarjeta flotante con un anillo de
  progreso y se pueden cancelar.

### Ajustes

En los ajustes se eligen el tema (sistema, oscuro o claro), la opacidad del
cristal, la fuente del editor, las opciones del autocompletado y del
formato, los avisos activos, el límite de filas y los **atajos de teclado**,
que se pueden cambiar todos.

![Ajustes](docs/capturas/ajustes.png)

![Tema claro](docs/capturas/inicio-claro.png)

## Atajos de teclado

| Atajo | Acción |
|---|---|
| Ctrl+Intro | ejecutar la sentencia del cursor (o la selección) |
| Ctrl+Mayús+Intro | ejecutar el script entero |
| Ctrl+. | cancelar |
| Ctrl+Espacio | autocompletar |
| Ctrl+E | explicar la consulta en español |
| Ctrl+Mayús+E / Ctrl+Alt+E | plan de ejecución / con ANALYZE |
| Ctrl+Mayús+F | formatear |
| Ctrl+/ | comentar o descomentar |
| Ctrl+K | búsqueda global |
| Ctrl+T / Ctrl+W | pestaña de editor nueva / cerrar pestaña |
| Ctrl+S | guardar el script o los cambios |
| Ctrl+Mayús+N | conexión nueva |
| Ctrl+Mayús+A | asistente «¿Qué quieres consultar?» |
| Ctrl+Mayús+B | constructor visual |
| Ctrl+Mayús+D | diagrama de relaciones |
| Ctrl+Mayús+G | gráfico del resultado |
| Ctrl+B / Ctrl+J | mostrar u ocultar el navegador / el panel inferior |
| Ctrl+H | historial |
| F5 | refrescar |
| Alt+Mayús+C / Alt+Mayús+R | confirmar / deshacer la transacción |
| Ctrl+, | ajustes |
| Ctrl+? | lista de atajos |
| F2 o Intro (cuadrícula) | editar la celda con el foco |
| Ctrl+0 (cuadrícula) | poner NULL en la celda |
| Menú o Mayús+F10 (navegador) | menú del objeto elegido |

## Instalar

### Paquete .deb (Debian, Ubuntu y derivadas)

Descarga `dbcontroler_<versión>_amd64.deb` de la página de
[Releases](https://github.com/Rain1971/DBcontroler/releases) e instálalo:

```sh
sudo apt install ./dbcontroler_0.1.0_amd64.deb
```

Necesita GTK 4.16 o posterior (Debian 13, Ubuntu 24.10 o más recientes).
Para generar el paquete desde el código:

```sh
empaquetado/construir-deb.sh
sudo apt install ./target/paquetes/dbcontroler_0.1.0_amd64.deb
```

El paquete instala el binario `dbcontroler`, el lanzador, el icono y la
página de manual (`man dbcontroler`).

### En la carpeta personal, sin administrador

```sh
empaquetado/instalar-local.sh                # compila e instala en ~/.local
empaquetado/instalar-local.sh --desinstalar  # lo quita (no toca sus datos)
```

## Compilar

Se necesita lo siguiente:

* Rust 1.93 o posterior.
* Las bibliotecas de desarrollo de GTK 4.16 o posterior (`libgtk-4-dev`).
* Opcionalmente, las de GtkSourceView 5 (`libgtksourceview-5-dev`) para el
  editor.

Sin GtkSourceView, se compila con
`cargo build -p dbcontroler-gui --no-default-features`, y el editor usa
GtkTextView con resaltado propio.

```sh
cargo build --release
./target/release/dbcontroler
```

Opciones de la línea de órdenes:

| Opción | Efecto |
|---|---|
| `--aislado` | llavero en memoria; no guarda la sesión del editor |
| `--captura <archivo.png> <pantalla>` | dibuja una pantalla en un PNG y termina (implica `--aislado`); con el sufijo `-claro`, en tema claro |
| `--version`, `--help` | versión y ayuda |

## Integración con el escritorio

* **Hyprland**: la ventana es translúcida y el desenfoque lo pone el
  compositor. La clase de la ventana es `es.rafaelsalas.dbcontroler`.
  Configuración recomendada (la aplicación no la instala):

  ```ini
  decoration {
      blur {
          enabled = true
          size = 8
          passes = 3
      }
  }
  # Opcional: que la ventana no se atenúe al perder el foco.
  windowrulev2 = opacity 1.0 override 1.0 override, class:^(es\.rafaelsalas\.dbcontroler)$
  ```

* **GNOME**: Mutter no desenfoca, así que la opacidad por defecto es mayor
  (0,92) para que se lea bien sobre cualquier fondo. Se puede ajustar en
  Ajustes.
* **Tema**: «Sistema» sigue la preferencia clara u oscura del escritorio
  (portal de escritorio o `gtk-application-prefer-dark-theme`).
* **Estilo propio**: `~/.config/dbcontroler/estilo.css` se carga encima de
  la hoja de estilo de la aplicación.

## Pruebas

```sh
cargo test --workspace
```

Las pruebas contra servidores reales están marcadas `#[ignore]`. El guion
`scripts/servidores-prueba.sh` arranca instancias **privadas** de MariaDB y
PostgreSQL con las siguientes condiciones:

* Se ejecutan como usuario normal.
* Los datos van a una carpeta temporal.
* Escuchan solo en 127.0.0.1, en puertos altos.
* No tocan los servicios del sistema.

```sh
source scripts/servidores-prueba.sh arrancar
cargo test -p dbcontroler-motor -- --ignored
scripts/servidores-prueba.sh parar
```

Las instancias llevan TLS moderno con certificados autofirmados generados
en la carpeta temporal. `arrancar-tls-antiguo` añade una MariaDB y un
PostgreSQL que solo aceptan TLS 1.2 con el cifrado CBC `AES256-SHA`, que
rustls rechaza. Con ellos, `tests/tls.rs` comprueba la conexión sin cifrar
del modo preferido y los mensajes de error:

```sh
source scripts/servidores-prueba.sh arrancar
source scripts/servidores-prueba.sh arrancar-tls-antiguo
cargo test -p dbcontroler-motor --test tls -- --include-ignored
scripts/servidores-prueba.sh parar
```

Para SQL Server, defina `DBC_TEST_MSSQL=mssql://usuario:clave@host:puerto/base`.

### Datos de demostración y capturas

Las capturas de esta página se hicieron solo con datos inventados.

1. El ejemplo `datos_ejemplo` crea una base SQLite de una **tienda** y otra
   de una **biblioteca**, con sus perfiles. Si están definidas
   `DBC_TEST_PG` o `DBC_TEST_MYSQL`, crea también la tienda en esos
   servidores de prueba.

   ```sh
   cargo run -p dbcontroler-gui --example datos_ejemplo -- /tmp/dbc-demo
   ```

2. Las capturas se hacen con el backend broadway de GTK, sin abrir ventanas
   en el escritorio:

   ```sh
   gtk4-broadwayd --address 127.0.0.1 :7 &
   XDG_CONFIG_HOME=/tmp/dbc-demo/config XDG_DATA_HOME=/tmp/dbc-demo/datos \
   XDG_CACHE_HOME=/tmp/dbc-demo/cache GDK_BACKEND=broadway BROADWAY_DISPLAY=:7 \
     ./target/release/dbcontroler --captura docs/capturas/inicio.png inicio
   ```

## Estructura

| Paquete | Contenido |
|---|---|
| `dbcontroler-sql` | asistente de consultas: dialectos, léxico, autocompletado, formato, validación, explicación, traducción de errores, constructor visual, asistente guiado, DDL y plantillas |
| `dbcontroler-motor` | conexiones y controladores (sqlx y tiberius), introspección, ejecución por lotes con cancelación, edición, plan, importación, exportación, volcado, historial, llavero, túnel SSH e importación de DBeaver |
| `dbcontroler-gui` | la aplicación `dbcontroler` (GTK 4) |

El diseño completo está en [docs/DISENO.md](docs/DISENO.md).

## Archivos del usuario

| Ruta | Contenido |
|---|---|
| `~/.config/dbcontroler/conexiones.toml` | perfiles de conexión (sin contraseñas) |
| `~/.config/dbcontroler/interfaz.toml` | preferencias y atajos |
| `~/.config/dbcontroler/estilo.css` | hoja de estilo propia (opcional) |
| `~/.config/dbcontroler/plantillas.toml` | plantillas propias del editor |
| `~/.config/dbcontroler/hosts_conocidos` | huellas de los servidores SSH aceptados |
| `~/.local/share/dbcontroler/` | historial, scripts guardados y pestañas abiertas del editor |
| `~/.cache/dbcontroler/` | caché de los catálogos (se puede borrar) |

## Solución de problemas

**«No se ha podido llegar al servidor»**. La conexión se rechazó, el nombre
no se resuelve, la red no llega o el servidor no respondió a tiempo.
Compruebe el nombre, el puerto, el cortafuegos y que el servidor está en
marcha. Este mensaje solo sale cuando de verdad no se llega al servidor. Si
el servidor responde pero algo falla después (TLS, contraseña, base
inexistente), el mensaje lo dice.

**«El servidor ha respondido, pero no se ha podido acordar el cifrado de
la conexión (TLS)»**. Es el caso típico de MySQL 5.5, 5.6 y 5.7
compilados con yaSSL, de servidores con cifrados CBC antiguos o de
servidores que solo admiten TLS 1.0 o 1.1. DBcontroler rechaza esas
versiones y cifrados por seguridad. El detalle técnico, al final del
mensaje, suele ser `received fatal alert: HandshakeFailure`. Hay dos
opciones:

* Actualizar el servidor, o configurar en él TLS 1.2 o superior con
  cifrados modernos: `tls_version` y `ssl_cipher` en MySQL y MariaDB,
  `ssl_min_protocol_version` y `ssl_ciphers` en PostgreSQL.
* Si la red es de confianza, elegir «Cifrar si el servidor puede», que
  conecta sin cifrar y lo avisa, o «Sin cifrar».

En SQL Server el inicio de sesión va siempre cifrado, así que la única
solución es activar TLS 1.2 en el servidor (en SQL Server 2008 a 2014 hace
falta la actualización que lo añade).

**«sin cifrar (el servidor solo ofrece un cifrado antiguo)»** en la barra.
La conexión funciona, pero los datos viajan en claro, como en el caso
anterior. Para cifrarla, actualice o configure TLS en el servidor.

## Licencia

MIT. Copyright (c) 2026 Rafael Salas. Ver [LICENSE](LICENSE).
