# Diseño de DBcontroler

DBcontroler es un gestor de bases de datos de escritorio escrito en Rust,
alternativa a DBeaver Community pensada para ser más visual y más sencilla,
con ayuda para escribir consultas. Motores: MySQL, MariaDB, PostgreSQL,
SQLite y SQL Server. Interfaz GTK 4 de «cristal» que se ve bien en Hyprland
(desenfoque del compositor) y en GNOME.

Este documento es el contrato entre los equipos: las firmas públicas que
aquí se describen ya existen en el código (con `todo!()` donde falta la
implementación) y compilan. Cambiar una firma pública exige actualizar este
documento en el mismo cambio y avisar al otro equipo.

Índice:

1. Principios
2. Espacio de trabajo y dependencias
3. `dbcontroler-sql` (asistente de consultas)
4. `dbcontroler-motor` (conexiones y motores)
5. `dbcontroler-gui` (interfaz)
6. Seguridad
7. Rendimiento
8. Pruebas
9. Empaquetado
10. División del trabajo
11. Decisiones abiertas y riesgos

---

## 1. Principios

* **Visual antes que textual.** Todo lo que se puede ver (relaciones entre
  tablas, plan de ejecución, uniones de una consulta) se dibuja. El SQL
  siempre está a un clic, y lo que se hace visualmente produce SQL legible.
* **Ayuda sin servicios externos.** Autocompletado, validación,
  explicación, traducción de errores y asistente guiado son deterministas,
  locales y en español. Ningún dato sale del equipo salvo hacia la base de
  datos configurada.
* **Seguro por defecto.** Contraseñas en el llavero, confirmación en
  producción, edición solo por clave, nada destructivo sin revisar el SQL.
* **Nunca bloquear el hilo de GTK.** Toda E/S va al runtime del motor; la
  interfaz recibe resultados por canales.
* **Escala.** La cuadrícula aguanta millones de filas; exportar no pasa por
  memoria.
* **Español en todo**: interfaz, documentación, comentarios y mensajes de
  error. Identificadores en español (los tipos de bibliotecas, en inglés).

---

## 2. Espacio de trabajo y dependencias

```
DBcontroler/
├── Cargo.toml              espacio de trabajo (resolver 3, edición 2024, rust 1.93)
├── Cargo.lock              versiones fijadas (se versiona)
├── crates/
│   ├── dbcontroler-sql/    asistente de consultas, sin red ni GUI
│   ├── dbcontroler-motor/  conexiones, controladores, datos, fachada
│   └── dbcontroler-gui/    binario `dbcontroler` (GTK 4)
├── docs/DISENO.md, docs/capturas/
├── empaquetado/            .desktop, icono, construir-deb.sh (pendiente)
└── scripts/servidores-prueba.sh
```

Dependencias entre paquetes: `sql` ← `motor` ← `gui`. `sql` no conoce al
motor: el motor le pasa un `Catalogo` y recibe SQL, diagnósticos y
modelos. La interfaz usa los dos.

### 2.1 Versiones

Política: solo versiones publicadas hace más de dos semanas, compatibles
con rustc 1.93 (sin `rustup`) y con licencias permisivas. El resolver 3
tiene en cuenta `rust-version`. Las versiones exactas están en
`Cargo.lock`; se comprobaron las fechas de publicación de **todas** las
dependencias transitivas con el índice de crates.io (corte: 16-11-2026) y
se bajaron las demasiado nuevas con `cargo update --precise`. Antes de
hacer `cargo update`, repetir esa comprobación.

| Paquete | Versión | Uso |
|---|---|---|
| sqlx | 0.8.6 | MySQL, MariaDB, PostgreSQL, SQLite (incluida) — rustls + raíces del sistema; sin macros |
| tiberius | 0.13.0 | SQL Server (TDS 7.3, rustls, sin `winauth`) |
| tokio / tokio-util | 1.54 / 0.7.20 | runtime del motor; `compat` para tiberius |
| futures, async-trait, async-channel | 0.3 / 0.1 / 2.5 | futuros, traits con objetos, canales motor→GUI |
| russh | 0.65.1 | túnel SSH (proveedor `ring`, sin aws-lc) |
| secret-service | 5.2 | llavero (D-Bus con zbus, cifrado en Rust) |
| rustls | 0.23 | se instala `ring` como proveedor por defecto (`motor::iniciar`) |
| sqlparser | 0.63 | analizador y tokenizador por dialecto |
| sqlformat | 0.5.0 | base del formateador |
| csv, rust_xlsxwriter 0.102, calamine 0.38 | | importar y exportar (Excel con la característica `excel`, activa por defecto); rust_xlsxwriter con `constant_memory` (hojas en un temporal, no en memoria) |
| quick-xml 0.41 | | planes XML de SQL Server |
| libsqlite3-sys 0.30.1 | | la misma que usa sqlx (MIT): `sqlite3_interrupt` para cancelar y `sqlite3_column_decltype` para los tipos declarados |
| aes 0.9, cbc 0.2 | | descifrar las credenciales de DBeaver |
| serde, serde_json, toml 1.2, chrono, uuid, rust_decimal, base64, zeroize, thiserror | | comunes |
| gtk4 0.11 (`v4_16`) | | interfaz |
| sourceview5 0.11 (`v5_16`) | | editor; característica `sourceview` de la GUI (por defecto) |

Licencias: todas MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0, CC0 o
equivalentes (r-efi ofrece MIT). Ninguna GPL, LGPL obligatoria, AGPL ni
MPL (por eso no se usa `dirs`, que arrastra `option-ext` MPL: las rutas
XDG se calculan a mano). `tiberius` activa `aws-lc-rs` a través de
`tokio-rustls`; su licencia es permisiva (ISC/Apache/MIT/BSD) y compila
sin cmake, pero para que rustls no dude entre dos proveedores se llama a
`dbcontroler_motor::iniciar()` al arrancar.

`sourceview5` va detrás de la característica `sourceview` de la GUI,
activa por defecto (GtkSourceView 5.18 instalado); con
`--no-default-features` se compila sin ella y el editor usa un
GtkTextView.

### 2.2 Verificación obligatoria

```sh
export CARGO_TARGET_DIR="$PWD/target"
cargo build --workspace --release
cargo test --workspace
RUSTFLAGS="-D warnings" cargo check --workspace --all-targets
```

`sql` y `motor` están completos: ninguno lleva `todo!()` ni `allow` de
esqueleto. Las pruebas de este esqueleto solo tocan
lo ya implementado.

---

## 3. `dbcontroler-sql`

Puro, síncrono y determinista. Errores: `dbcontroler_sql::Error`
(`Sintaxis {mensaje, posicion, rango}`, `NoRepresentable`,
`FraseNoEntendida`, `NoSoportado {operacion, dialecto}`, `Invalido`).
Posiciones: `Rango = Range<usize>` en bytes (siempre en límites UTF-8) y
`Posicion {linea, columna}` desde 1, columna en caracteres.

### 3.1 `dialecto` — `Dialecto { MySql, MariaDb, Postgres, Sqlite, SqlServer }`

| Método | Hecho | Qué hace |
|---|---|---|
| `nombre()`, `Display` | sí | «PostgreSQL»… |
| `analizador() -> Box<dyn sqlparser::Dialect>` | sí | MySQL/MariaDB → `MySqlDialect`, etc. |
| `comillas()`, `citar(id)`, `citar_si_hace_falta(id)`, `calificado(esq, nombre)` | sí | `` `x` ``, `"x"`, `[x]`; duplica la comilla de cierre; cita si hay mayúsculas (PostgreSQL), no ASCII, espacios o palabra reservada |
| `calificado_en_base(base, esq, nombre)` | sí | SQL Server con base: `CONTABILIDAD.dbo.X` (sin esquema, `CONTABILIDAD..X`), cada parte citada por separado (`[CONT.2018].dbo.[Cola.Env]`); en los demás motores ignora la base (ver §4.17) |
| `literal_texto(s)` | sí | `'…'` con `''`; en MySQL duplica `\`; `N'…'` en SQL Server si no es ASCII |
| `parametro(n)` | sí | `?`, `$n`, `@Pn` |
| `forma_limite()` | sí | `LimitOffset` o `TopOffsetFetch` |
| `tiene_returning()`, `ddl_transaccional()`, `separador_lotes()` | sí | |
| `es_reservada(p)` | sí | lista mínima que obliga a citar |
| `palabras_clave() -> Vec<&str>` | sí | comunes + propias, ordenadas y sin repetir (`LIMIT` no en SQL Server, `FULL JOIN` no en MySQL/MariaDB, `NULLS FIRST/LAST` en PostgreSQL y SQLite) |
| `funciones() -> &[FuncionSql]` | sí | `FuncionSql {nombre, firma, descripcion (es), familia: FamiliaFuncion}`; comunes + propias de cada motor |
| `funcion(nombre) -> Option<&FuncionSql>` | sí (nuevo) | búsqueda sin distinguir mayúsculas |
| `literal_booleano(bool)`, `concatenar(&[&str])` | sí (nuevo) | `TRUE`/`1`; `CONCAT(…)`, `a + b`, `a \|\| b` |

### 3.2 `catalogo`

`Catalogo {dialecto, esquema_por_defecto, esquemas, tablas: Vec<TablaCat>, rutinas: Vec<RutinaCat>}`,
`TablaCat {tabla: RefTabla, tipo: TipoTablaCat, columnas: Vec<ColumnaCat>, foraneas: Vec<ForaneaCat>, filas_aprox, comentario}`,
`ColumnaCat {nombre, tipo, nulable, en_clave_primaria, comentario}`,
`ForaneaCat {nombre, columnas, destino: RefTabla, columnas_destino}`,
`RefTabla {base: Option, esquema: Option, nombre}` (`new(esquema, nombre)`,
`en_base(base, esquema, nombre)`, `sin_base()`, `completo()` para mostrar
y `sql(dialecto)` = `calificado_en_base`; `base` con `serde(default)`).
`Catalogo` lleva además `base` (la base de la que se leyó: un nombre de tres
partes de otra base no se resuelve con él) y `ruta_busqueda` (dónde busca
el servidor un nombre sin calificar: el `search_path` de PostgreSQL, el
esquema del usuario y `dbo` en SQL Server, la base actual en MySQL; vacía =
solo `esquema_por_defecto`), los dos con `serde(default)`.

Implementado: `Catalogo::vacio`, `tabla(esquema, nombre)` (exacto y luego
sin mayúsculas; sin esquema prefiere el de por defecto si hay varias),
`tabla_en(base, esquema, nombre)` (`None` si la base no es la del
catálogo), `es_su_base(base)` (siempre sí en MySQL, MariaDB y SQLite),
`ruta()`, `foraneas_entre(a, b)`, `TablaCat::columna`,
`TablaCat::clave_primaria`. Las tablas del catálogo no llevan base (la
lleva el catálogo). En MySQL/MariaDB el «esquema» es la base de datos.

### 3.3 `lexico`

* `tokenizar(dialecto, sql) -> Result<Vec<TokenSql>>`:
  `TokenSql {clase: ClaseToken, texto, valor, rango, posicion}`. Los
  tokens cubren el texto entero (incluidos espacios y comentarios), así
  que sirven para resaltar. Errores del tokenizador traducidos.
* `tokenizar_tolerante(dialecto, sql) -> Vec<TokenSql>`: nunca
  falla; el resto tras el error es un token `Desconocido`/`Texto`.
* `dividir_sentencias(dialecto, script) -> Vec<Sentencia>`:
  `;` fuera de textos, comentarios, `$$…$$`, `BEGIN…END` de
  disparadores (SQLite, MySQL), `DELIMITER x` de MySQL/MariaDB, líneas
  `GO` (SQL Server, también `GO n`).
* `sentencia_en(dialecto, script, cursor)` (hecho sobre la anterior): la
  sentencia que ejecuta Ctrl+Intro.
* `dividir_sentencias` usa un escáner propio (no el tokenizador de
  `sqlparser`) para entender `DELIMITER` y `GO`. Reglas concretas:
  `GO n` repite el lote (sus sentencias aparecen `n` veces con el mismo
  rango); en SQL Server un lote con `DECLARE`, un `CREATE/ALTER` de rutina,
  disparador o vista, o un bloque `BEGIN … END`, va entero hasta el
  siguiente `GO` (las variables viven en el lote); `BEGIN … END` (y
  `CASE … END` dentro) solo cuentan en `CREATE TRIGGER/PROCEDURE/FUNCTION/
  EVENT`; `END IF/LOOP/WHILE/REPEAT` de MySQL no cierran bloque. Las
  sentencias que solo tienen comentarios se omiten.
* `TokenSql::{es, es_relleno, es_palabra, es_signo}` (nuevo): ayudas para
  recorrer tokens.

### 3.4 `completado`

`completar(&Catalogo, sql, cursor, &OpcionesCompletado) -> Completado {contexto, reemplazar, prefijo, sugerencias}`;
`Sugerencia {tipo: TipoSugerencia, etiqueta, insertar, detalle, documentacion, puntuacion}`.
`Contexto`: `InicioSentencia`, `NombreTabla`, `TrasJoin {tabla_nueva}`,
`ColumnasDe {tabla}`, `Expresion`, `ListaSeleccion`, `Desconocido`.
`tablas_de_la_consulta(&Catalogo, sql, cursor) -> Vec<TablaEnConsulta {tabla, alias}>`.
`alias_para(tabla, existentes)`: iniciales de las palabras
(`lineas_pedido` → `lp`), con número si choca.

Reglas:

1. Se trabaja con `tokenizar_tolerante` sobre la sentencia del cursor; se
   localizan las cláusulas por palabras clave a nivel 0 de paréntesis.
2. Tras `FROM`/`JOIN`/`UPDATE`/`INTO`/`TABLE`: tablas y vistas (esquema
   por defecto primero, después por coincidencia), esquemas con `.` final.
   Con `alias_automaticos`, `pedidos p`.
3. Tras `JOIN x` sin `ON`: uniones completas por FK con cada tabla ya
   presente, en los dos sentidos (`ON p.cliente_id = c.id`), puntuación
   máxima. Con varias columnas, todas con `AND`.
4. Tras `alias.`: columnas de esa tabla, con tipo como detalle y
   `PK`/`FK → tabla` en la documentación.
5. En expresiones: columnas de todas las tablas de la consulta (calificadas
   si el nombre se repite), alias, funciones (`COUNT(${1:*})`), palabras
   clave que encajan por posición (`WHERE`, `GROUP BY`, `ORDER BY`,
   `LIMIT`/`TOP`, `AND`, `IS NULL`…).
6. Puntuación: prefijo exacto > prefijo sin mayúsculas > difusa
   (subsecuencia: `cid` → `cliente_id`); +bonus por uso reciente (la GUI
   pasa el historial de aceptadas en una versión futura).
7. Bases: tras `base.esquema.` solo se proponen tablas si la base es la
   del catálogo; las columnas de `base.esquema.tabla` de otra base no se
   proponen (no son las de la tabla homónima de esta base). Una tabla cuyo
   nombre está en varios esquemas se inserta siempre calificada
   (`ventas.pedidos`): sin calificar, el servidor elegiría según su ruta
   de búsqueda, que un `USE` o un `SET search_path` cambian.

Tiempo objetivo: < 5 ms con 5000 tablas (el editor lo llama en cada
pulsación tras 120 ms sin teclear).

Implementado así: la sentencia del cursor se analiza con
`tokenizar_tolerante` (módulo interno `analisis`: profundidad de
paréntesis, ámbitos de subconsulta, tablas con alias tras FROM, JOIN,
UPDATE, INTO, TABLE, USING y comas del FROM, nombres de CTE). Dentro de una
subconsulta se ven las tablas de su ámbito y de los que la contienen. No se
completa dentro de textos ni comentarios. Al principio de la sentencia se
ofrecen también las plantillas de serie (`TipoSugerencia::Plantilla`, el
`insertar` lleva los marcadores). La documentación de las tablas solo se
escribe para las sugerencias que quedan tras recortar a `maximo`. Medido en
`--release` con 5000 tablas de 21 columnas: unos 2 ms listando tablas o
uniones por FK, < 0,2 ms en expresiones (prueba `rapido_con_5000_tablas`).

### 3.5 `formato`

`formatear(dialecto, sql, &OpcionesFormato) -> String` (hecho sobre
`sqlformat`), `OpcionesFormato {sangria (0 = tab), palabras_clave: CasoPalabras, lineas_entre_sentencias, joins_arriba, ancho_en_linea, comas_delante}`.
`en_una_linea(dialecto, sql)` quita comentarios y junta espacios (historial y
títulos); `comas_delante` mueve las comas de final de línea al principio de
la siguiente. Prueba de propiedad: el formato no cambia los tokens
significativos (sin distinguir mayúsculas en las palabras).
Atajo: Ctrl+Mayús+F (todo o la selección).

### 3.6 `validacion`

`validar(&Catalogo, sql, &OpcionesValidacion) -> Vec<Diagnostico>`;
`Diagnostico {codigo: CodigoDiagnostico, severidad: Severidad, mensaje, ayuda, rango, arreglos: Vec<Arreglo {titulo, rango, reemplazo}>}`;
`Severidad {Consejo, Aviso, Error, Peligro}`;
`requiere_confirmacion(&[Diagnostico])`;
`clasificar(dialecto, sentencia) -> ClaseSentencia {Lectura, Modificacion, Definicion, Transaccion, Otra}`.

| Código | Severidad | Mensaje (ejemplo) | Arreglo |
|---|---|---|---|
| `Sintaxis` | Error | «Falta cerrar un paréntesis» | — |
| `UpdateSinWhere` | Peligro | «UPDATE sin WHERE: cambiará las ~1.200 filas de clientes» | «Añadir WHERE» |
| `DeleteSinWhere` | Peligro | «DELETE sin WHERE: borrará todas las filas de pedidos» | «Añadir WHERE» |
| `Destructiva` | Peligro | «DROP TABLE borra la tabla y sus datos» | — |
| `SelectAsteriscoGrande` | Aviso | «SELECT * sobre pedidos (~2,5 M filas) sin LIMIT» | «Añadir LIMIT 1000» |
| `ProductoCartesiano` | Aviso | «clientes y pedidos no están unidas: saldrán 1.200 × 2,5 M filas» | «Unir por pedidos.cliente_id» |
| `TablaInexistente` / `ColumnaInexistente` | Error | «No existe la columna "nombr" en clientes. ¿"nombre"?» | sustituir |
| `ColumnaAmbigua` | Error | «"id" está en clientes y en pedidos: indique cuál» | calificar |
| `IgualNulo` | Aviso | «= NULL nunca es cierto; use IS NULL» | sustituir |
| `FaltaEnGroupBy` | Error | «pais no está en GROUP BY ni agregada» | añadir |
| `NotInConNulos` | Aviso | «NOT IN con una columna que admite NULL puede no devolver nada» | — |
| `LikeSinIndice` | Consejo | «LIKE '%…' no puede usar índices» | — |
| `OrdenInnecesario` | Consejo | «ORDER BY en subconsulta sin LIMIT no sirve» | quitar |

Sin catálogo (o con catálogo vacío) se hacen las comprobaciones que no
dependen del esquema: sintaxis, UPDATE/DELETE sin WHERE, destructivas,
`= NULL`, producto cartesiano, GROUP BY incompleto, LIKE con comodín delante
y ORDER BY innecesario. Las de nombres (tabla/columna inexistente o
ambigua), `SELECT *` grande y `NOT IN` con nulos necesitan catálogo.
«Grande» = `filas_tabla_grande` (100 000 por defecto).

Criterios para no dar falsos positivos (todos con prueba):

* UPDATE/DELETE sin WHERE: no avisa si hay JOIN, LIMIT o TOP (MySQL y SQL
  Server limitan o restringen así), ni con `WHERE CURRENT OF`.
* Destructiva: Peligro para `DROP TABLE/SCHEMA/DATABASE`, `TRUNCATE` y
  `ALTER TABLE … DROP [COLUMN]`; Aviso para el resto de DROP (vistas,
  índices…), que no borran datos.
* `= NULL`: no en asignaciones (`SET`, `ON DUPLICATE KEY UPDATE`, `DO
  UPDATE SET`, `DECLARE`/`SET @x` de SQL Server).
* Nombres: se ignoran esquemas del sistema (`information_schema`,
  `pg_catalog`, `sys`…), tablas `pg_*`, `sqlite_*`, `#temporales`,
  nombres de tres partes, esquemas que no están en el catálogo, tablas
  creadas en el mismo script, CTE, subconsultas, funciones de tabla,
  columnas especiales (`rowid`, `ctid`, `CURRENT_DATE`…), alias de salida
  en ORDER BY/GROUP BY/HAVING y el primer argumento de `DATEADD`,
  `DATEDIFF`, `TIMESTAMPDIFF`… (es una unidad). Con `USING`/`NATURAL` no se
  marca ambigüedad.
* Bases: `base.esquema.tabla` de otra base que la del catálogo no se
  resuelve con el catálogo (sus columnas no se comprueban contra una
  tabla homónima de esta base); de la misma base, sí. Un nombre sin
  calificar que solo está en un esquema fuera de `Catalogo::ruta()` da un
  Aviso (`TablaInexistente`) con el arreglo `esquema.tabla` (el servidor no
  la encontrará); en SQLite no (busca en todas las bases adjuntas).
* GROUP BY: acepta la dependencia funcional (agrupar por la clave primaria
  permite el resto de columnas de esa tabla), `GROUP BY 2`, alias y
  expresiones iguales; Error en PostgreSQL, SQL Server y MySQL, Aviso en
  MariaDB y SQLite.
* Producto cartesiano: solo si ninguna condición del WHERE une los grupos
  y todas las columnas sin calificar se pueden resolver; `CROSS JOIN` es
  intencionado y no avisa.
* Errores del analizador: solo se informan en SELECT/INSERT/UPDATE/DELETE/
  WITH/VALUES (el DDL y las órdenes propias de cada motor no se marcan) o
  si la primera palabra es una errata de una conocida (`SELEC`).

Prueba de integración: el SQL que generan el constructor y el asistente
para peticiones al azar no da ningún diagnóstico de Error ni de Peligro.

### 3.7 `explicacion`

`explicar(dialecto, sql, Option<&Catalogo>) -> Result<Vec<Explicacion {resumen, pasos: Vec<Paso {texto, rango}>, advertencias}>>`.
Orden lógico de evaluación; los pasos enlazan con el rango del SQL (la
interfaz lo resalta al pasar el ratón). Cubre SELECT (uniones de cada
tipo explicadas con palabras: «solo las que tienen pareja», «todas las de
clientes aunque no tengan pedidos»), subconsultas, CTE, UNION, ventanas,
INSERT…SELECT, UPDATE con JOIN, DELETE, MERGE, DDL básico.

### 3.8 `errores`

`traducir(dialecto, &ErrorServidor, Option<&Catalogo>) -> ErrorTraducido {categoria: CategoriaError, titulo, explicacion, sugerencia, reintentable, original}`.
`ErrorServidor {sqlstate, codigo, mensaje, posicion, detalle, pista}` lo
rellena el controlador. `parecidos(nombre, candidatos)` (hecho,
Levenshtein). Tabla mínima por motor: sintaxis (42601, 1064, 102/156),
tabla inexistente (42P01, 1146, 208, `no such table`), columna (42703,
1054, 207, `no such column`), duplicada (23505, 1062, 2627/2601,
`UNIQUE constraint failed`), FK (23503, 1451/1452, 547), NOT NULL (23502,
1048, 515), tipos (22P02, 1366, 245), permisos (42501, 1142, 229),
autenticación (28P01, 1045, 18456), bloqueo (40P01, 1213, 1205, `database
is locked`), tiempo (57014, 3024), conexión (08xxx, 2002/2003/2013).

### 3.8b `usuarios` — usuarios, roles y permisos

Sin red, como el resto del paquete: la interfaz ejecuta las consultas.

* Modelo: `Cuenta {nombre, host, tipo: Usuario|Rol|RolFijo|Grupo, atributos,
  limite_conexiones, caduca, autenticacion, miembro_de, roles_base,
  usuario_en_base, de_sistema}`, `Permiso {privilegio, ambito, estado:
  Concedido|ConDelegacion|Denegado, columnas}`, `AmbitoPermiso {Servidor,
  Base, Esquema, TodasLasTablas, Objeto}`, `DetalleCuenta`.
* Lectura: `consultas_cuentas` / `consultas_permisos` (con alias fijos y
  algunas opcionales según la versión) → `cuentas_desde` /
  `permisos_desde` a partir de `Conjunto` (columnas y filas en texto).
* Cambios: `diferencias_en(dialecto, antes, después, clave)` da la lista
  de `Cambio` en orden ejecutable y `sql_cambios` el script. Reglas de
  cada motor:
  * MySQL y MariaDB: la delegación es del nivel (`ajustar_delegacion`) y
    al quitar la última se revoca la `GRANT OPTION`. Los nombres de base
    se escapan en los GRANT. Las contraseñas con `\` se aplican quitando
    `NO_BACKSLASH_ESCAPES`.
  * PostgreSQL: verificador SCRAM calculado en el cliente. La pertenencia
    a un rol se quita de todos los concedentes (`GRANTED BY`, en un bloque
    `DO`).
  * SQL Server: inicio de sesión más usuario de la base; los permisos de
    servidor se dan con `master.sys.sp_executesql`. `MUST_CHANGE` va con
    la contraseña nueva.
* Submódulos `mysql`, `postgres` y `sqlserver`, cada uno con pruebas del
  SQL de todos los cambios y de la lectura de filas de ejemplo.

### 3.9 `constructor` — constructor visual

Modelo serializable (se guarda con el script como JSON en un comentario
final `-- dbcontroler:modelo {…}` para poder reabrirlo):

* `ModeloConsulta {tablas: Vec<NodoTabla>, uniones: Vec<Union>, columnas: Vec<ColumnaSalida>, distintas, filtro: GrupoCondiciones, agrupar: Vec<Expresion>, filtro_grupos, orden: Vec<Orden>, limite, desplazamiento, agrupacion_automatica}`
* `NodoTabla {id: IdNodo, tabla, alias, x, y, plegada, subconsulta: Option<Box<ModeloConsulta>>}`:
  con `subconsulta` la caja es una tabla derivada (`(SELECT …) alias`),
  `tabla` solo lleva el alias y sus columnas son las de salida
  (`columnas_nodo`, `columnas_salida`, `nombre_salida`; los agregados sin
  alias reciben uno automático, `suma_total`, `cuenta`…). Se anidan sin
  límite; `ModeloConsulta::en_ruta(&[ids])` da el modelo de un nivel.
  `Union {tipo: TipoUnion, izquierda, derecha, parejas, de_foranea}`,
  `ColumnaSalida {expresion: Expresion, agregado: Option<Agregado>, alias, visible}`,
  `Expresion {Columna(RefColumna), Todas(Option<IdNodo>), Libre(String)}`,
  `Condicion {izquierda, agregado, operador: Operador, valor: ValorFiltro, desactivada}`,
  `GrupoCondiciones {conector: Y|O, negado, elementos: Vec<ElementoFiltro>}`,
  `Orden {expresion, agregado, descendente, nulos_primero}`.
* `ModeloConsulta::{anadir_tabla, quitar_tabla, nodo, id_libre, problemas}`.
* `sugerir_uniones(&Catalogo, &ModeloConsulta, nueva) -> Vec<Union>`: las
  claves foráneas se buscan entre las tablas reales de las que salen las
  columnas de cada caja (también a través de subconsultas).
* Submódulo `cajas`: `nueva_subconsulta`, `agrupar_en_subconsulta` (las
  cajas elegidas pasan dentro con sus uniones; la subconsulta saca lo que
  se usa fuera, con `alias_columna` si el nombre se repite; los filtros se
  quedan fuera; avisa si hay uniones externas), `deshacer_subconsulta`
  (solo sin agregados, DISTINCT, orden ni límite, y sin unión externa si
  tiene filtros o varias tablas), `problemas_columnas` (columnas de una
  subconsulta usadas fuera que ya no salen), `marca_indice` y
  `avisos_indices` (uniones sin índice en ningún lado y filtros sin índice
  en tablas de 5000 filas o más; los índices los da la interfaz con
  `detalle_tabla`).
* `generar_sql(&ModeloConsulta, dialecto) -> Result<String>`: `LIMIT/OFFSET`
  o `TOP`/`OFFSET FETCH` (con `ORDER BY (SELECT NULL)` si falta orden),
  `Contiene` → `LIKE '%v%' ESCAPE '\'` escapando `%` y `_`,
  `Completa` en MySQL → no soportada (`Error::NoSoportado`), `Derecha` en
  SQLite < 3.39 → se invierte la unión.
* `desde_sql(dialecto, sql, Option<&Catalogo>) -> Result<ModeloConsulta>`:
  solo SELECT simples (uniones, WHERE con AND/OR/NOT, GROUP BY, HAVING,
  ORDER BY, LIMIT) y subconsultas con alias en FROM, que pasan a ser
  cajas; lo demás `NoRepresentable` con el motivo. SQL Server no admite
  ORDER BY en una subconsulta sin límite: `generar_sql` lo rechaza.
  Propiedad que deben cumplir las pruebas: `desde_sql(generar_sql(m)) == m`
  salvo posiciones del lienzo.
* Decisiones de la implementación:
  * Una `Condicion` con `ValorFiltro::Ninguno` y un operador de comparación
    es una condición libre: se escribe solo su expresión izquierda
    (`EXISTS (…)`, `a + b > 3`…). `desde_sql` la usa para todo predicado
    que no cabe en los operadores, en lugar de rechazar la consulta.
  * Los parámetros (`ValorFiltro::Parametro`) se escriben `:nombre` en
    todos los dialectos; la interfaz pide su valor al ejecutar.
  * Con varias tablas, las columnas van calificadas con el alias; con una
    sola, sin calificar y sin alias.
  * Booleanos `TRUE/FALSE` o `1/0`; en SQL Server las fechas de texto ISO
    pasan a `'AAAAMMDD'` o `'AAAA-MM-DDTHH:MM'`; `NULLS FIRST/LAST` se
    emula con `CASE` donde no existe; una tabla sin unir va con coma.
  * SQLite: una unión derecha se reescribe como izquierda empezando por la
    otra tabla cuando se puede y la consulta no es `SELECT *`.
  * `sugerir_uniones` propone primero las claves foráneas (las que salen
    de la tabla nueva antes) y, si no hay ninguna, las que sugieren los
    nombres (`cliente_id` ↔ `clientes.id`) con `de_foranea = false`.
* Nuevo: `anotar_modelo(sql, &modelo) -> String`, `modelo_anotado(sql) ->
  Option<ModeloConsulta>` y `quitar_anotacion(sql) -> &str` para el
  comentario final `-- dbcontroler:modelo {…}`. `desde_sql` devuelve el
  modelo anotado (con sus posiciones) si el SQL sigue siendo el que genera.

### 3.10 `asistente` — asistente guiado

`Accion {Ver, Contar, ContarDistintos, Sumar, Media, Maximo, Minimo}`
(`agregado()` hecho), `PeticionGuiada {accion, de, campos, donde: Vec<CondicionGuiada>, agrupar_por, ordenar, limite}`,
`a_modelo(&Catalogo, &PeticionGuiada) -> Result<ModeloConsulta>` (camino
de FK más corto, BFS sobre el grafo de claves, para los campos de otras
tablas), `interpretar(&Catalogo, frase) -> Result<Interpretacion {peticion, entendido, ignorado, confianza}>`.

Gramática del intérprete (sin tildes ni mayúsculas, singular/plural):
`[quiero] <verbo> [<campo> de] <tabla> [por <campo> [de|del <tabla>]]
[donde|con|que <condición> [y|o <condición>]…] [ordenado por <campo>
[de mayor a menor|de menor a mayor]] [los <n> primeros|primeros <n>]`.
Condiciones: `es/igual a`, `no es`, `mayor/menor que`, `al menos`, `como
mucho`, `entre … y …`, `contiene`, `empieza por`, `termina en`, `es uno de
a, b, c`, `está vacío/es nulo`, fechas relativas (`hoy`, `ayer`, `esta
semana`, `este mes`, `este año`, `últimos n días`). Los nombres se
comparan con los del catálogo y sus comentarios. Ejemplo: «cuántos pedidos
por país del cliente con total mayor que 100 de mayor a menor, los 10
primeros».

Implementado. Además de la gramática: valores entre comillas tal cual,
números escritos con letras («diez»), «sin email» (vacío), «es a o b»
(lista), unidades tras los números («100 euros»), «más recientes/antiguos»
(ordena por la columna de fecha), «los 3 últimos», «total de pedidos» sin
campo (contar) y «por categoría» (columna descriptiva de la tabla
relacionada: `nombre`, `titulo`…). Las condiciones se unen con Y; una «o»
entre condiciones queda en `ignorado`. `a_modelo` convierte los valores
según el tipo de la columna (sí/no, `31/01/2026`, `12,5`) y las fechas
relativas en rangos con las funciones de cada dialecto; las uniones de
hija a madre con FK que admite NULL son LEFT JOIN. Nuevo:
`describir(&PeticionGuiada) -> String` (la frase de `entendido`).

### 3.11 `plantillas`

`Plantilla {atajo, nombre, descripcion, cuerpo, dialectos, propia}`,
`de_serie(dialecto)`, `expandir(cuerpo) -> Expandida {texto, campos: Vec<Campo {numero, rangos}>}`.
Marcadores `${n:texto}`, `$n`, `$0`, `$$`. Las del usuario en
`plantillas.toml` (`[[plantilla]]`). En el editor: escribir el atajo +
Tab.

Implementado. Nuevo: `leer_toml(texto) -> Result<Vec<Plantilla>>`,
`escribir_toml(&[Plantilla]) -> String` y `combinar(dialecto, propias)`
(una propia con el mismo atajo sustituye a la de serie). Por eso
`dbcontroler-sql` depende ahora de `toml` (la versión del espacio de
trabajo, ya fijada en `Cargo.lock`). `\$`, `\}` y `\\` escapan dentro de
los cuerpos; si no hay `$0`, el cursor acaba al final.

### 3.12 `ddl` — diseñador de tablas

`DefinicionTabla {tabla, columnas: Vec<DefColumna>, clave_primaria, nombre_clave_primaria, unicas, comprobaciones, foraneas: Vec<DefForanea>, indices: Vec<DefIndice>, comentario, opciones}`,
`TipoColumna` genérico (`Booleano`, `Entero16/32/64`, `Decimal{p,e}`,
`Real32/64`, `Texto{longitud}`, `TextoFijo`, `TextoLargo`, `Binario`,
`Fecha`, `Hora`, `FechaHora`, `FechaHoraZona`, `Uuid`, `Json`,
`Nativo(String)`) con `sql(dialecto)` y `desde_servidor(dialecto, tipo)`.
`crear_tabla`, `alterar_tabla(antes, despues)` (renombrados por
`nombre_original`), `borrar_tabla` → `ScriptDdl {sentencias, avisos, destructivo}`.

| Genérico | MySQL/MariaDB | PostgreSQL | SQLite | SQL Server |
|---|---|---|---|---|
| Booleano | `tinyint(1)` | `boolean` | `integer` | `bit` |
| Entero32 + autoincremento | `int AUTO_INCREMENT` | `integer GENERATED BY DEFAULT AS IDENTITY` | `INTEGER PRIMARY KEY` | `int IDENTITY(1,1)` |
| Entero64 | `bigint` | `bigint` | `integer` | `bigint` |
| Decimal | `decimal(p,e)` | `numeric(p,e)` | `numeric` | `decimal(p,e)` |
| Texto(n) | `varchar(n)` | `varchar(n)` | `text` | `nvarchar(n)` |
| TextoLargo | `longtext` | `text` | `text` | `nvarchar(max)` |
| Binario | `varbinary(n)`/`longblob` | `bytea` | `blob` | `varbinary(n|max)` |
| FechaHora | `datetime(6)` | `timestamp` | `text` (ISO 8601) | `datetime2` |
| FechaHoraZona | `timestamp` (UTC) | `timestamptz` | `text` | `datetimeoffset` |
| Uuid | `char(36)` (`uuid` en MariaDB ≥ 10.7) | `uuid` | `text` | `uniqueidentifier` |
| Json | `json` | `jsonb` | `text` | `nvarchar(max)` |

SQLite: lo que `ALTER TABLE` no admite (cambiar tipo, quitar PK, añadir
FK) se hace con la receta oficial de 12 pasos (tabla nueva, copiar,
borrar, renombrar, recrear índices y disparadores) con `foreign_keys=OFF`
durante el cambio, con aviso.

Implementado. Notas: `alterar_tabla` exige el nombre de las restricciones
que se quitan (lo da la introspección); en PostgreSQL la clave primaria sin
nombre se toma como `<tabla>_pkey`; en SQL Server quitar un DEFAULT busca
el nombre de la restricción en `sys.default_constraints`, y cambiar
IDENTITY o una columna calculada es `Error::NoSoportado`. En SQLite, lo
que ALTER no admite reconstruye la tabla con su propia transacción
(`PRAGMA foreign_keys = OFF`, `BEGIN` … `PRAGMA foreign_key_check`,
`COMMIT`, `PRAGMA foreign_keys = ON`): el motor debe ejecutar ese script
tal cual, sin envolverlo en otra transacción. Con `tabla.base` (SQL
Server), el script actúa en esa base aunque la sesión esté en otra:
`ALTER TABLE`, `CREATE TABLE`/`INDEX` y `DROP TABLE` con tres partes;
`sp_rename` y las propiedades extendidas como `CONTABILIDAD.sys.sp_rename`
con el nombre de dos partes que aceptan; el DEFAULT se busca en
`CONTABILIDAD.sys.default_constraints` con `OBJECT_ID('[CONTABILIDAD].[dbo].[X]')`
(cada parte citada: un nombre con punto no se parte). Las claves foráneas
apuntan siempre a su misma base (`REFERENCES` sin base). Los índices parciales en
MySQL/MariaDB y `SET DEFAULT` en sus claves foráneas son
`Error::NoSoportado`. Nuevo: `ScriptDdl::texto()` (las sentencias con `;`).

### 3.13 `explicacion` y `errores` (notas)

* `explicar` devuelve `Error::Sintaxis` solo si el texto es una única
  sentencia que no se puede analizar; en un script, esa sentencia se
  explica con una frase genérica. Las advertencias salen de `validar`
  (Aviso o más).
* `traducir` reconoce primero el código del motor, después el SQLSTATE y
  por último el texto del mensaje (SQLite). Extrae el nombre del objeto y
  el valor repetido (PostgreSQL `DETAIL`, MySQL `Duplicate entry`, SQL
  Server `duplicate key value is (…)`), propone nombres parecidos con el
  catálogo y usa la pista del servidor si no hay otra sugerencia.

---

## 4. `dbcontroler-motor`

Errores: `dbcontroler_motor::Error` (`Inalcanzable`, `Conexion`,
`Autenticacion`, `Servidor(ErrorServidor)`, `Cancelado`, `TiempoAgotado`,
`SoloLectura`, `RequiereConfirmacion`, `SinClave`, `FilaCambiada
{esperadas, afectadas}`, `NoSoportado`, `Ssh`, `Tls`, `NegociacionTls
{detalle, inicio_siempre_cifrado}`, `Llavero`, `Configuracion`, `Formato`,
`SesionCerrada`, `Sql`, `Io`, `Interno`) con `traducir(dialecto, catalogo)`,
`reintentable()`, `es_de_conexion()` y `explicacion()`.

Fallos al conectar, de más a menos temprano (la interfaz da un mensaje
distinto a cada uno y solo el primero dice «No se ha podido llegar al
servidor»):

| Error | Cuándo | Origen |
|---|---|---|
| `Inalcanzable` | conexión rechazada, host o red inalcanzables, nombre que no se resuelve, sin respuesta en `espera_conexion_s` (en SQLite, que es un archivo, esto último es `TiempoAgotado`) | `io::ErrorKind` (`tls::error_io`) y `con_espera` |
| `NegociacionTls` | el servidor respondió y anuncia TLS, pero no hay versión ni cifrado en común con rustls | alerta del acuerdo (`HandshakeFailure`, `ProtocolVersion`…), `PeerIncompatible`, certificado ilegible (ver §4.5.1) |
| `Tls` | certificado que no se puede verificar, archivos PEM, servidor sin TLS cuando se exige | resto de errores TLS |
| `Autenticacion` | usuario o contraseña | SQLSTATE `28…`, MySQL 1045/1698, SQL Server 18456 |
| `Conexion` | la conexión se cortó o el protocolo falló | resto de E/S y de protocolo |
| `Servidor` | cualquier otro error del servidor, también la base inexistente (`3D000`, 1049), que se traduce |  |

### 4.1 Valores (`valor`)

`Motor {MySql, MariaDb, Postgres, Sqlite, SqlServer}` con `dialecto()`,
`nombre()`, `puerto_por_defecto()`, `icono()`.

`Valor`: `Nulo`, `Booleano`, `Entero(i64)`, `EnteroSinSigno(u64)`,
`Real(f64)`, `Decimal(String)` (exacto, sin límite), `Texto`, `Binario`,
`Fecha`, `Hora`, `FechaHora`, `FechaHoraZona`, `Uuid`, `Json`,
`Lista(Vec<Valor>)`, `Recortado(Box<Recorte {inicio, bytes, binario}>)`,
`Otro(Box<ValorOtro {tipo, texto}>)`. Ocupa 40 bytes (hay una prueba).
`mostrar()`, `tipo()`, `desde_texto(texto, TipoLogico)` (mensajes en
español; acepta coma decimal, `0x…` en binarios, fechas ISO y
día/mes/año, `{a,b}` o JSON en listas) y `comparar(&Valor)` (NULL al
final, números de cualquier representación entre sí, decimales exactos,
textos en orden natural sin mayúsculas ni tildes). `Fila = Box<[Valor]>`.
Funciones públicas de apoyo (nuevas): `comparar_natural`, `plegar`,
`normalizar_decimal`, `desde_hex`, `leer_fecha`, `leer_hora`,
`leer_fecha_hora`, `leer_fecha_hora_zona`, `desde_json`,
`leer_lista_postgres`.
`Columna {nombre, tipo_servidor, tipo: TipoLogico, nulable, longitud, precision, escala, origen: Option<OrigenColumna {tabla, columna}>}`.

Correspondencia de tipos (resumen; cada controlador documenta el resto):

| Lógico | MySQL/MariaDB | PostgreSQL | SQLite | SQL Server |
|---|---|---|---|---|
| Booleano | `BOOL`/`TINYINT(1)` con 0 o 1 (otro valor, Entero) | `bool` | `BOOLEAN` con 0 o 1 | `bit` |
| Entero | enteros, `YEAR` | `int2/4/8`, `oid` | `INTEGER` | `tinyint`…`bigint` |
| Decimal | `DECIMAL` | `numeric`, `money` (texto) | — | `decimal`, `money` (4 decimales exactos hasta unos 9·10¹¹) |
| Texto | `CHAR`, `VARCHAR`, `TEXT`, `ENUM`, `SET` | `text`, `varchar`, `char`, `name`, `citext`, enumerados | `TEXT` | `char`…`nvarchar(max)` |
| FechaHora | `DATETIME`, `TIMESTAMP` (hora de pared de la zona de la sesión) | `timestamp` | texto con el tipo declarado de fecha, solo si al reescribirlo queda igual | `datetime`, `datetime2`, `smalldatetime` |
| FechaHoraZona | — | `timestamptz` | — | `datetimeoffset` |
| Json | `JSON` | `json`, `jsonb` | — | — |
| Lista | — | arrays | — | — |
| Otro | `GEOMETRY` (SRID y WKB enteros, `0x…`), `BIT(n)` | `interval`, `inet`, rangos, geometría, enumerados y tipos de extensiones que llegan sin resolver, `tsvector`, `pg_lsn` | — | `xml`, `geography`, `hierarchyid`, `sql_variant` |

Notas de fidelidad (para editar, exportar y volcar sin cambiar datos):

* SQLite guarda el texto tal cual: una fecha, un UUID o un decimal se
  convierten solo si al volver a escribirlos sale exactamente el mismo
  texto; si no (`2026-01-01T10:00:00`, un UUID en mayúsculas,
  `05/01/2026`), se quedan como texto. Un UUID guardado como BLOB se queda
  en binario. Así el WHERE de UPDATE y DELETE encuentra la fila leída.
* MySQL y MariaDB: sin `time_zone` en el perfil, la sesión usa la zona
  del servidor. Los `TIMESTAMP` se ven como la hora de la sesión; los
  volcados se hacen en UTC (`SET time_zone = '+00:00'` al principio, como
  mysqldump) y quitan `NO_BACKSLASH_ESCAPES` del `sql_mode`.
* PostgreSQL: al editar, cada valor se pasa como texto y se convierte en
  el servidor al tipo de la columna (`$1::pg_catalog.numeric`), así que
  enumerados, intervalos, `inet`, `money`, `char(n)` y `numeric` de
  cualquier tamaño se comparan y guardan sin pérdida. Los tipos sin `=`
  (json, xml, geométricos) no se usan para comprobar los originales.
* JSON: `serde_json` con `arbitrary_precision` y `preserve_order` (los
  números y el orden de las claves se conservan; solo cambian los
  espacios). El valor va en caja para que `Valor` siga ocupando 40 bytes.
* CSV: el campo sin comillas igual al marcador de NULL (vacío por
  defecto) es NULL; `""` es la cadena vacía. Los binarios se leen en la
  codificación con la que se exportaron (base64 o hexadecimal; `0x…`
  siempre).
* Volcados de PostgreSQL: antes de cada tabla, las secuencias de sus
  `serial` y `DEFAULT nextval()` (`CREATE SEQUENCE IF NOT EXISTS … OWNED
  BY`) y, tras los datos, `setval` con el último valor. En SQL Server, los
  datos de tablas con IDENTITY van entre `SET IDENTITY_INSERT … ON/OFF`.
* Restaurar en PostgreSQL con transacción y «continuar si falla»: cada
  sentencia va en su punto de guardado; si la transacción acaba
  abortada, se deshace y se avisa en lugar de dar un COMMIT que no
  confirma nada.

### 4.2 Rutas y archivos (`rutas`)

`Rutas {config, datos, cache}` (`desde_entorno()`, `en(base)`) y sus
archivos: `conexiones.toml`, `interfaz.toml`, `estilo.css`,
`plantillas.toml`, `hosts_conocidos` (config); `historial.jsonl`,
`scripts/`, `editor/` (datos); `catalogos/` (caché).
`escribir_atomico(ruta, bytes)`: temporal + `rename`, 600, carpeta 700.

### 4.3 Perfiles (`perfil`)

```toml
# Conexiones de DBcontroler. Las contraseñas están en el llavero del sistema.
version = 1

[[conexion]]
id = "5f0c…"                 # uuid v4
nombre = "Tienda (producción)"
motor = "postgres"           # mysql | mariadb | postgres | sqlite | sqlserver
host = "db.ejemplo.org"      # o /ruta/al/socket
puerto = 5432                # opcional
base = "tienda"
usuario = "lectura"
autenticacion = "llavero"    # llavero | preguntar | ninguna
entorno = "produccion"       # desarrollo | pruebas | produccion | ninguno
color = "#f38ba8"            # opcional (si no, el del entorno)
carpeta = "Clientes/ACME"
solo_lectura = false
confirmar = "auto"           # auto | siempre | peligroso
autocommit = true
espera_conexion_s = 15
filtro_esquemas = ["public", "ventas"]

[conexion.tls]
modo = "verificar_todo"      # desactivado | preferido | requerido | verificar_ca | verificar_todo
ca = "/ruta/ca.pem"

[conexion.ssh]
host = "bastion.ejemplo.org"
puerto = 22
usuario = "admin"
autenticacion = "agente"     # agente | clave | contrasena
clave_privada = "~/.ssh/id_ed25519"
mantener_vivo_s = 30

[conexion.opciones]
application_name = "DBcontroler"
```

SQLite: `archivo = "/ruta/tienda.sqlite"`; SQL Server con instancia:
`instancia = "SQLEXPRESS"`. API: `PerfilConexion::{nuevo, puerto_efectivo,
color_efectivo, confirma_todo, destino_legible, validar}` y `Perfiles::{cargar,
guardar, buscar, poner, quitar, carpetas}` (todo hecho, con pruebas).

### 4.4 Secretos (`secretos`)

`Secreto` (se borra al soltarlo, `Debug` = `***`), `TipoSecreto {Base,
Ssh, FraseSsh}`, `ClaveSecreto {conexion, tipo}`, `SecretosPerfil`.
Trait async `Llavero {guardar, leer, borrar, borrar_perfil, disponible}`;
`LlaveroSistema` (Secret Service, atributos `aplicacion=dbcontroler`,
`conexion`, `tipo`; hecho, nunca se usa en las pruebas) y `LlaveroMemoria`
(hecho; el de las pruebas). Nuevo: `secretos::etiqueta(nombre, tipo)`. Si no hay
Secret Service, la GUI lo avisa una vez y los perfiles pasan a
«Preguntar».

### 4.5 Controladores (`controlador`, `motores`)

```rust
#[async_trait] pub trait Controlador: Send + Sync {
    fn motor(&self) -> Motor;
    async fn conectar(&self, destino: &DestinoConexion) -> Result<Box<dyn Sesion>>;
    async fn probar(&self, destino: &DestinoConexion) -> Result<InfoServidor>; // por defecto
}
#[async_trait] pub trait Sesion: Send {
    fn motor(&self) -> Motor;  fn dialecto(&self) -> Dialecto;
    async fn info(&mut self) -> Result<InfoServidor>;
    async fn usar(&mut self, ambito: &Ambito) -> Result<()>;
    async fn ejecutar(&mut self, p: &Peticion, salida: &Salida, control: &Control) -> Result<ResumenEjecucion>;
    fn cancelador(&self) -> Option<Arc<dyn CanceladorServidor>>;
    async fn empezar(&mut self, a: Option<Aislamiento>) -> Result<()>;
    async fn confirmar(&mut self) -> Result<()>;  async fn deshacer(&mut self) -> Result<()>;
    fn en_transaccion(&self) -> bool;
    async fn bases_de_datos(&mut self) -> Result<Vec<BaseDatos>>;
    async fn esquemas(&mut self, base: Option<&str>) -> Result<Vec<Esquema>>;
    async fn objetos(&mut self, ambito: &Ambito, tipos: &[TipoObjeto]) -> Result<Vec<ObjetoResumen>>;
    async fn detalle_tabla / detalle_rutina / detalle_secuencia(&mut self, o: &RefObjeto) -> …;
    async fn ddl(&mut self, o: &RefObjeto) -> Result<String>;
    async fn catalogo(&mut self, ambito: &Ambito) -> Result<Catalogo>;
    async fn contar_filas(&mut self, o: &RefObjeto, control: &Control) -> Result<u64>;
    async fn plan(&mut self, sql: &str, analizar: bool) -> Result<Plan>;
    async fn aplicar(&mut self, lote: &LoteCambios) -> Result<ResultadoCambios>;
    async fn viva(&mut self) -> bool;
    async fn adjuntas(&mut self) -> Result<Vec<(String, String)>>;      // SQLite; por defecto, ninguna
    async fn adjuntar(&mut self, bases: &[(String, String)]) -> Result<()>;
    async fn cerrar(self: Box<Self>) -> Result<()>;
}
#[async_trait] pub trait CanceladorServidor: Send + Sync { async fn cancelar(&self) -> Result<()>; }
```

`DestinoConexion {perfil, contrasena, host, puerto, nombre_aplicacion}`
(`directo(perfil, contrasena)`), `motores::controlador(Motor) -> Arc<dyn Controlador>`.
Implementaciones: `ControladorMySql {motor}`/`SesionMySql` (sqlx
`MySqlConnection`), `ControladorPostgres`/`SesionPostgres`
(`PgConnection`), `ControladorSqlite`/`SesionSqlite` (`SqliteConnection`),
`ControladorSqlServer`/`SesionSqlServer` (`tiberius::Client<FlujoTds>`).
Cada módulo lleva en su cabecera las notas de implementación (conexión,
varios conjuntos, cancelación, introspección, DDL y plan).

#### 4.5.1 TLS al conectar (`tls`)

| Modo del perfil | MySQL/MariaDB (`ssl_mode`) | PostgreSQL (`sslmode`) | SQL Server |
|---|---|---|---|
| `desactivado` | `Disabled` | `disable` | `EncryptionLevel::Off` (solo el inicio de sesión cifrado) |
| `preferido` (por defecto) | `Preferred` + reserva sin TLS | `prefer` + reserva sin TLS | `On` + `trust_cert` |
| `requerido` | `Required` | `require` | `Required` + `trust_cert` |
| `verificar_ca` / `verificar_todo` | `VerifyCa` / `VerifyIdentity` | `verify-ca` / `verify-full` | `Required` con verificación |

rustls (el TLS de sqlx y tiberius) solo admite TLS 1.2 y 1.3 con cifrados
AEAD. Un servidor que anuncia TLS pero solo ofrece TLS 1.0 o 1.1 o
cifrados CBC (MySQL 5.5 a 5.7 compilados con yaSSL, servidores con
`ssl_cipher` o `ssl_ciphers` restringidos) hace fallar el acuerdo con una
alerta `HandshakeFailure`. sqlx entrega ese fallo como `io::Error`
(`InvalidData`) que envuelve el `rustls::Error`; tiberius solo conserva el
texto.

* **Clasificación** (`tls::es_negociacion`, `tls::texto_es_negociacion`,
  `tls::negociacion_en_io`): es «de negociación» una alerta
  `HandshakeFailure`, `ProtocolVersion`, `InsufficientSecurity`,
  `IllegalParameter`, `DecodeError` o `UnsupportedExtension`; un
  `PeerIncompatible` (sin cifrados, versiones o grupos en común);
  `PeerMisbehaved`, `InvalidMessage` o un mensaje del acuerdo inesperado; y
  un certificado del servidor ilegible (`BadEncoding`) o firmado con un
  algoritmo que no se admite. No lo es: un certificado que no se puede
  verificar (autoridad, nombre, caducidad), las alertas de certificado
  del cliente (`BadCertificate`, `UnknownCA`, `AccessDenied`…), la E/S
  (rechazo, corte, fin de flujo inesperado, que también puede ser la red)
  ni los errores del servidor.
* **Reserva** (`tls::con_reserva`): solo en `preferido` y solo tras un
  `NegociacionTls`, se repite la conexión **una vez** con TLS desactivado,
  como hacen libpq con `sslmode=prefer` y Connector/J con `useSSL`. Un
  error de contraseña, de red o de certificado no provoca el reintento;
  si el segundo intento falla, se devuelve su error. En `requerido` y
  `verificar_*` no hay reintento nunca. La sesión queda marcada:
  `InfoServidor::cifrado_antiguo = true` y `cifrada = Some(false)`
  («sin cifrar (el servidor solo ofrece un cifrado antiguo)»,
  `tls::MARCA_CIFRADO_ANTIGUO`). En PostgreSQL las reconexiones internas
  (cambio de base) van ya sin TLS y conservan la marca; el cancelador usa
  las mismas opciones que la sesión.
* La reserva no rebaja la seguridad de `preferido`: ese modo ya no
  verifica el certificado y acepta un servidor que no anuncia TLS, así
  que alguien en medio podía igualmente dejar la conexión sin cifrar.
  Quien necesite cifrado debe elegir `requerido` o `verificar_*`.
* **SQL Server**: no hay reserva. En TDS el inicio de sesión va cifrado
  incluso con `Off`; ir sin TLS de verdad exige declarar que el cliente
  no admite cifrado (`ENCRYPT_NOT_SUP`), con lo que la contraseña viajaría
  casi en claro. El fallo se informa como `NegociacionTls` con
  `inicio_siempre_cifrado`, y el mensaje no propone «Sin cifrar».
* **Mensaje** (`tls::explicar_negociacion`, `Error::explicacion`): el
  servidor ha respondido pero no se ha podido acordar el cifrado;
  probablemente solo admite TLS antiguo (TLS 1.0 o 1.1, o cifrados
  obsoletos), que DBcontroler rechaza por seguridad; opciones: actualizar
  o configurar TLS 1.2 o superior en el servidor, o, si la red es de
  confianza, «Cifrar si el servidor puede» o «Sin cifrar»; y al final el
  detalle técnico de rustls.

Reglas para todos:

* Se usan conexiones sueltas (no `Pool`) porque la sesión de trabajo debe
  conservar su estado (transacción, `USE`, variables).
* `ejecutar` convierte errores de sentencia en `ResumenSentencia.error`
  (con SQLSTATE y código) y solo devuelve `Err` si la conexión se pierde.
* Los textos y binarios mayores que `max_bytes_celda` se recortan.
* Transacciones: `autocommit = false` abre transacción implícita en la
  primera sentencia que modifica.
* Solo lectura del perfil: además de la comprobación de la fachada,
  `SET SESSION TRANSACTION READ ONLY` (MySQL), `default_transaction_read_only`
  (PostgreSQL), `query_only` (SQLite), `ApplicationIntent=ReadOnly` (SQL Server).

### 4.6 Ejecución (`ejecucion`)

`Peticion {sql, dividir, parametros, tamano_lote (500), max_bytes_celda (256 KiB), al_fallar: AlFallar, tiempo_limite, confirmada, origen: OrigenPeticion, base}` (`Peticion::new`).
`base`: la base en la que debe ejecutarse (§4.17).
`Control {cancelacion: Cancelacion, cupo: Cupo}`: `Cancelacion`
(`cancelar`, `cancelada`, `esperar`) sobre `CancellationToken`; `Cupo`
(`ilimitado`, `con(n)`, `ampliar(Option<n>)`, `cerrar`, `tomar(n)`,
`agotado`) — hechos y probados.
`EventoEjecucion`: `Sentencia {indice, sql, rango, posicion}`,
`Columnas {conjunto, sentencia, columnas: Arc<[Columna]>}`,
`Filas {conjunto, filas}`, `FinConjunto {conjunto, filas, completo}`,
`EsperandoCupo {conjunto}`, `Mensaje {sentencia, nivel, texto}`,
`FinSentencia(ResumenSentencia)`.
`ResumenSentencia {indice, clase, afectadas, devueltas, hasta_primera_fila, duracion, error}`,
`ResumenEjecucion {sentencias, duracion, cancelada, transaccion_abierta, base}` (`base`: donde ha quedado la sesión, la pone la fachada),
`Salida = async_channel::Sender<EventoEjecucion>`, `Aislamiento`.

Flujo de una sentencia: `Sentencia` → (`Columnas` → `Filas`* →
[`EsperandoCupo` … ] → `FinConjunto`)* → `Mensaje`* → `FinSentencia`.

### 4.7 Introspección (`introspeccion`)

`TipoObjeto` (tablas, vistas, materializadas, externas, procedimientos,
funciones, disparadores, secuencias, índices, tipos, extensiones, eventos,
sinónimos) con `plural()` y `tiene_filas()`.
`RefObjeto {base, esquema, nombre, tipo}` (`ref_tabla()` con la base,
`sql(dialecto)`, `base_de_trabajo(motor)`; ver §4.17), `Ambito
{Servidor, Base, Esquema {base, esquema}}`, `BaseDatos`, `Esquema`,
`ObjetoResumen {objeto, comentario, filas_aprox, tamano_bytes, creado, modificado, tabla}`,
`ColumnaTabla`, `ClavePrimaria`, `ClaveForanea`, `Indice` (+
`ColumnaIndice`), `Restriccion` (+ `TipoRestriccion`), `Disparador`,
`DetalleTabla {resumen, columnas, clave_primaria, foraneas, referenciada_por, indices, restricciones, disparadores, definicion_vista, opciones}`
(`clave_de_fila()`), `DetalleRutina`, `ParametroRutina`,
`DetalleSecuencia`, `InfoServidor {motor, version_texto, version, usuario, base_actual, esquema_actual, id_sesion, zona_horaria, solo_lectura}`,
`InfoServidor::base_de_trabajo()`, `Ambito::de_trabajo(motor, base)`,
`a_catalogo(dialecto, esquema_por_defecto, esquemas, tablas, rutinas) -> Catalogo`.

Correspondencia base/esquema: PostgreSQL y SQL Server usan los dos;
MySQL/MariaDB ponen la base en `esquema` (`base = None`); SQLite usa las
bases adjuntas como esquemas. El catálogo se pide en pocas consultas
masivas por ámbito (no una por tabla) y se guarda en
`cache/catalogos/<id>.json` para que el autocompletado funcione al
instante en la siguiente sesión.

### 4.8 Plan (`plan`)

`Plan {raiz: NodoPlan, analizado, tiempo_planificacion_ms, tiempo_ejecucion_ms, original}`,
`NodoPlan {clase: ClaseOperacion, operacion (es), operacion_original, objeto, indice, condicion, coste_inicio, coste_total, filas_estimadas, filas_reales, bucles, tiempo_ms, detalles, avisos, hijos}`.
Analizadores: `desde_postgres_json`, `desde_mysql_json`,
`desde_mysql_arbol`, `desde_sqlite`, `desde_sqlserver_xml`. Avisos
automáticos: escaneo completo de tabla grande, estimación ×10 errónea,
ordenación o hash en disco, bucle anidado con muchas filas internas. Con
`analizar` y una sentencia que modifica, se ejecuta dentro de una
transacción que se deshace (y la GUI lo advierte antes).

### 4.9 Edición (`edicion`)

`CambioFila {Insertar {valores}, Actualizar {clave, cambios, originales}, Borrar {clave}}`,
`LoteCambios {tabla, clave, cambios, comprobar_originales, devolver_filas}`,
`SentenciaPreparada {sql, parametros, esperadas}`,
`ResultadoCambios {insertadas, actualizadas, borradas, filas}`.
`preparar(dialecto, &LoteCambios)`, `vista_previa(dialecto, &LoteCambios)`
y `literal(dialecto, &Valor)` están hechos y probados: WHERE siempre por
la clave completa (si la clave del cambio no coincide exactamente con la
de la tabla → `SinClave`), `IS NULL` para nulos, parámetros siempre,
bloqueo optimista opcional con los originales. `Sesion::aplicar` ejecuta
el lote en una transacción y comprueba `esperadas`.

### 4.10 Resultados en memoria (`resultado`)

`TablaResultados {columnas, incompleta, …}`: `new`, `anadir(lote)`,
`len`, `total`, `fila(i)`, `indice_original(i)`, `reemplazar`,
`aplicar_vista(&[OrdenMemoria], &[FiltroMemoria])` (hecho: NULL al final
también en descendente, filtro sin mayúsculas ni tildes),
`quitar_vista`, `bytes_estimados`. La vista es una permutación de `u32`.

### 4.11 Importar, exportar y volcar (`transferencia`, `volcado`)

`Formato {Csv, Json, JsonLineas, Excel, SqlInsert}` (`extension`,
`por_extension`), `OpcionesCsv`, `CodificacionBinario`,
`OpcionesExportacion` (`new`), trait `EscritorFilas {empezar, escribir,
terminar}`, `escritor(Write, opciones)`, `escritor_archivo(ruta,
opciones)` (temporal + `rename`), `OpcionesImportacion`, trait
`LectorFilas {columnas, siguiente}`, `lector(ruta, opciones)`,
`muestra(ruta, opciones, n) -> MuestraImportacion` (separador y tipos
deducidos), `PlanImportacion {archivo, opciones, destino, correspondencias, crear, vaciar, filas_por_lote, al_fallar}`,
`InformeImportacion`. Volcado: `OpcionesVolcado {objetos, estructura,
datos, borrar_antes, filas_por_insert, transaccion, destino, base}`,
`OpcionesRestauracion {origen, continuar_si_falla, transaccion, base}`,
`InformeVolcado`. El volcado lee cada tabla con su nombre completo
(`trabajos::nombre_sql`: la base en SQL Server) y escribe en el archivo el
nombre sin la base (`nombre_archivo`: `esquema.tabla` en PostgreSQL y SQL
Server, solo la tabla en MySQL, MariaDB y SQLite, como el DDL de sus
servidores), para restaurarlo en la base que se elija. Las tablas se
identifican por esquema y nombre (dos homónimas de esquemas distintos no
se confunden). Sin objetos: todos los esquemas de la base (SQL Server y
PostgreSQL), la base actual (MySQL) o main (SQLite).

### 4.12 DBeaver (`dbeaver`)

`buscar(home) -> Vec<PathBuf>` (instalación normal, Flatpak, Snap),
`leer(data_sources, con_contrasenas) -> ImportacionDbeaver {conexiones: Vec<ConexionImportada {perfil, id_dbeaver, secretos, avisos}>, omitidas}`,
`descifrar_credenciales(bytes)`. Correspondencias: `provider`/`driver`
→ `Motor` (`mysql`, `mariadb`, `postgresql`, `sqlite`, `sqlserver`/
`mssql`), `configuration.type` (`prod`, `test`, `dev`) → `Entorno`,
`folder` → `carpeta`, `read-only` → `solo_lectura`, `handlers.ssh_tunnel`
→ `ssh`. Lo demás se omite con aviso.

### 4.13 Historial y scripts (`historial`)

`EntradaHistorial {fecha, conexion, nombre_conexion, base, sql, clase, duracion_ms, filas, error, favorita}`,
`FiltroHistorial`, `Historial::{abrir, anotar, buscar, marcar_favorita, vaciar}`,
`ScriptGuardado {ruta, nombre, conexion, base, modificado, bytes}`,
`Scripts::{en, listar, leer, guardar, guardar_en, renombrar, a_la_papelera}`
(`guardar_en` recuerda la base en una segunda línea de cabecera,
`-- dbcontroler: base=…`, que `leer` quita). La base del historial es la
de la sesión cuando se ejecutó la consulta.

### 4.14 Túnel SSH (`ssh`)

`InteraccionSsh {aceptar_host, pedir_secreto}`, `ParametrosTunel`,
`Tunel::{abrir, puerto_local, cerrar}` (se cierra al soltarlo). Escucha
solo en 127.0.0.1, puerto libre. Huella desconocida → pregunta; huella
distinta → error sin preguntar.

### 4.15 Fachada (`fachada`)

```text
GTK (hilo principal)                         runtime tokio del motor
──────────────────────                       ─────────────────────────────
servicio.ejecutar(c, peticion, cupo) ──────▶ cola de la sesión de trabajo de c
   ◀── Ejecucion { eventos (async_channel acotado), cancelacion, cupo, fin }
glib::spawn_future_local(async {             tarea de la sesión:
   while let Ok(ev) = eventos.recv().await       Sesion::ejecutar(…, &salida, &control)
       cuadricula.anadir(ev) …                   └─ historial, avisos
   let resumen = fin.await; })
servicio.detalle_tabla(c, obj) ────────────▶ cola de la sesión de metadatos de c
   ◀── Pendiente<DetalleTabla>
eventos_servicio.recv() ◀────────────────── Pregunta / ConexionPerdida / Historial / Aviso
```

* `Pendiente<T>`: `Future<Output = Result<T>>` sobre un `oneshot`;
  `nuevo`, `listo`, `esperar_bloqueando` (solo pruebas). Hecho.
* `Servicio::iniciar(ConfigServicio {rutas, llavero, hilos, capacidad_eventos, maximo_historial}) -> (Servicio, Receiver<EventoServicio>)`,
  `lanzar(futuro)`, `apagar()` — hechos.
* Perfiles: `perfiles`, `guardar_perfil`, `borrar_perfil`, `probar`,
  `importar_dbeaver`.
* Conexiones: `abrir(perfil) -> ConexionAbierta {id: IdConexion, perfil, info}`,
  `cerrar`, `reconectar` (vuelve a la base en la que estaba la sesión),
  `usar`.
* Ejecución: `ejecutar(c, Peticion, Cupo) -> Ejecucion`, `empezar`,
  `confirmar`, `deshacer`, `plan(c, sql, analizar, base)`,
  `aplicar(c, lote, confirmado)`.
* Metadatos: `bases_de_datos`, `esquemas`, `objetos`, `detalle_tabla`,
  `detalle_rutina`, `detalle_secuencia`, `ddl`, `catalogo(c, ambito,
  rapido) -> Pendiente<Arc<Catalogo>>`, `contar_filas`.
* Trabajos: `exportar(c, origen, opciones, destino, base)`, `importar`,
  `volcar`, `restaurar` → `Trabajo<T> {progreso: Receiver<Progreso>,
  cancelacion, fin}`. Cada trabajo abre su sesión y la pasa a su base: la
  de la tabla (exportar una tabla, importar, volcar objetos), `base` (la
  consulta de una pestaña) u `opciones.base`.
* `historial(filtro)`.
* `EventoServicio {Pregunta(Pregunta), ConexionPerdida, Historial, Aviso}`,
  `Pregunta {HostSsh {…, respuesta: oneshot<bool>}, Secreto {conexion, mensaje, respuesta: oneshot<Option<(Secreto, bool)>>}}`.

Cada conexión abierta = una tarea por sesión (trabajo y metadatos) con
una cola `tokio::mpsc` de órdenes. Comprobaciones de la fachada antes de
`ejecutar` y `aplicar`: solo lectura → `SoloLectura`; `confirma_todo()` o
diagnósticos `Peligro` sin `confirmada` → `RequiereConfirmacion(motivo)`.
Un `viva()` cada 60 s en las sesiones ociosas; si falla, `ConexionPerdida`.

### 4.17 Bases y esquemas de los objetos

Una sola forma de nombrar un objeto: `RefObjeto {base, esquema, nombre}`
(el árbol rellena la base en SQL Server y PostgreSQL y el esquema = base
en MySQL y MariaDB), que pasa a SQL con `RefObjeto::sql(d)` /
`RefTabla::sql(d)` = `Dialecto::calificado_en_base`:

| Motor | Nombre en el SQL | Otra base |
|---|---|---|
| SQL Server | `base.esquema.objeto` siempre que se conoce la base | el nombre de tres partes basta para leer, editar, vaciar o borrar; los procedimientos del sistema van como `base.sys.sp_…` |
| MySQL, MariaDB | `base.tabla` (la base es el esquema) | igual |
| PostgreSQL | `esquema.tabla` | otra base exige otra conexión: la sesión pasa a ella (`Peticion::base`) |
| SQLite | `adjunta.tabla` | las bases adjuntas son esquemas |

Base de trabajo (`RefObjeto::base_de_trabajo`, `InfoServidor::base_de_trabajo`,
`Ambito::de_trabajo`): la base en SQL Server y PostgreSQL, el esquema en
MySQL y MariaDB, ninguna en SQLite. Reglas:

* La sesión de trabajo es una por conexión y la comparten las pestañas:
  la base no es de la sesión sino de cada petición. `Peticion::base`,
  `plan(…, base)` y la base de los trabajos hacen que la fachada pase la
  sesión a esa base antes de ejecutar (`USE` en SQL Server y MySQL, otra
  conexión en PostgreSQL, con error si hay una transacción abierta) y, si
  no puede, no ejecuta: nada se ejecuta en otra base con un objeto del
  mismo nombre. `ResumenEjecucion::base` dice dónde ha quedado la sesión
  (tras un `USE` del script) y la fachada lo anota en la conexión para
  reconectar en esa base.
* Los controladores detectan el `USE` de un script buscando la palabra
  sin más (`USE[x]`, ``USE`x` `` o con un salto de línea) y releen
  `DB_NAME()`/`DATABASE()`; PostgreSQL relee `current_schema()` tras
  `SET search_path`.
* Metadatos: SQL Server lee cada objeto en su base (`USE` y vuelta, con
  la base anotada siguiendo a la sesión, y `OBJECT_ID` de tres partes;
  también secuencias y sinónimos; si no puede volver, olvida la base
  anotada para releerla). PostgreSQL lleva la sesión de metadatos a la
  base del objeto o del ámbito y, sin base, a la del perfil (desplegar
  otra base en el árbol no deja la sesión «en ella» para lo siguiente).
  El lote de edición de PostgreSQL con `tabla.base` se aplica en esa base.
* La edición de filas (`LoteCambios::tabla` con la base), el diseñador
  (§3.12), «Vaciar» y «Borrar» generan siempre el nombre completo.
* SQLite: las bases adjuntas con ATTACH en el editor se recuerdan
  (`Sesion::adjuntas`, `Sesion::adjuntar`) y se repiten en la sesión de
  metadatos, en las de los trabajos y al reconectar.

### 4.16 Estado de la implementación

Todo el paquete está implementado y probado (ver §8). Notas que la
interfaz debe conocer:

* **Piezas internas comunes** (`motores::comun`, no públicas): un
  `Ejecutor` emite los eventos del contrato (lotes, cupo, cancelación,
  tiempo límite, resúmenes) para los cuatro motores; el bucle de un
  script (transacción implícita con `autocommit = false`, «Detener» que
  deshace la transacción que abrió el propio script) y `aplicar` (lote en
  una transacción o en un `SAVEPOINT` si ya hay una abierta) son
  comunes. Los trabajos largos viven en `trabajos` (interno).
* **Nuevo módulo público `sentencias`**: `dividir`, `clasificar` (usan el
  asistente y, si este fallara con un pánico, una versión sencilla
  propia para que la sesión no se caiga), `peligrosa` (validación del
  asistente + comprobación propia: UPDATE/DELETE sin WHERE, DROP,
  TRUNCATE, ALTER … DROP), `palabras`, `primera_palabra`, `es_lectura`.
* **Protocolos**: sin parámetros, PostgreSQL y MySQL usan el protocolo de
  texto (varias sentencias por petición, valores exactos); con
  parámetros, el binario. Un SELECT sin filas también manda su
  `Columnas` (con `describe`). En PostgreSQL los NULL de los parámetros
  van sin tipo (el servidor lo deduce).
* **SQLite**: el tipo de cada columna sale del tipo declarado
  (`sqlite3_column_decltype`, p. ej. `VARCHAR(200)`, `DECIMAL(8,2)`,
  `JSON`, `UUID`) o del valor. `DetalleTabla::opciones` lleva
  `("rowid", "sí")` si la tabla tiene rowid: `clave_de_fila()` devuelve
  entonces `["rowid"]` cuando no hay clave primaria ni única no nula.
* **MySQL/MariaDB**: `sql_mode` sin `PIPES_AS_CONCAT` (sqlx lo añade por
  defecto); zona de la sesión UTC salvo la opción `time_zone` del perfil;
  las demás opciones del perfil se aplican como `SET SESSION`. MariaDB no
  admite `UPDATE … RETURNING`: en `aplicar` solo se devuelven las filas
  insertadas.
* **SQL Server**: lotes sin parámetros con `simple_query` (conservan
  `USE`, `SET` y `#temporales`); filas afectadas con `@@ROWCOUNT`.
* **Fachada**: comprueba solo lectura y confirmaciones antes de
  `ejecutar`, `aplicar`, `plan(analizar)`, `importar` y `restaurar`; en
  una conexión de solo lectura se permiten además `SET`, `USE`, `SHOW` y
  las órdenes de transacción. Los trabajos (`exportar`, `importar`,
  `volcar`, `restaurar`) abren una sesión propia (salvo SQLite en
  memoria). `importar` va en una transacción; con «Saltar», un lote que
  falla se repite fila a fila. `volcar` ordena las tablas por claves
  foráneas y no vuelca las columnas generadas.
* **API nueva** (añadidos, ninguna firma acordada ha cambiado):
  `plan::{ClaseOperacion::nombre, NodoPlan::{nuevo, recorrer}}`,
  `resultado::normalizar`, `transferencia::ArchivoAtomico`,
  `ssh::{EstadoHuella, comprobar_huella, huella}`, los canceladores
  `CanceladorSqlite`, `CanceladorPostgres`, `CanceladorMySql` y
  `CanceladorSqlServer`, y funciones de tipos de cada controlador
  (`motores::sqlite::tipo_logico_declarado`,
  `motores::{postgres, mysql, sqlserver}::tipo_logico`,
  `motores::sqlserver::{tipo_columna, tipo_completo, numeric_texto,
  valor_tds, sql_objetos, ddl_tabla}`). Las sesiones tienen campos
  internos nuevos (`pub(crate)`).

---

## 5. `dbcontroler-gui`

GTK 4.22 (crate `gtk4` 0.11, `v4_16`), sin libadwaita. Implementada: todas
las pantallas de §5.4 (ver §5.8 para el estado y los añadidos).

### 5.1 Identidad

* App id, icono y `StartupWMClass`: `es.rafaelsalas.dbcontroler`;
  binario `dbcontroler`.
* `empaquetado/dbcontroler.desktop` y `empaquetado/es.rafaelsalas.dbcontroler.svg`
  (el SVG también va dentro del ejecutable para el logotipo).
* Opciones: `--aislado` (llavero en memoria, sin tocar la sesión),
  `--captura <png> <pantalla>[-claro]` (implica `--aislado`),
  `--version`, `--help`.

### 5.2 Estilo de cristal (reutilizado de baksync)

Se copian y adaptan de `baksync/crates/baksync-gui/src/`: `estilo.css`
(paleta Catppuccin Mocha, capas translúcidas, brillo especular con
`box-shadow` interior, bordes finos, sombras, tema claro bajo la clase
`claro`), `estilo.rs` (tres proveedores CSS: el propio, la opacidad con
prioridad `APPLICATION + 1` y `~/.config/dbcontroler/estilo.css` con
prioridad `USER`), `widgets.rs` (tarjetas, etiquetas, avisos, diálogos
de cristal) y la barra de título propia de `app.rs` (`GtkWindowHandle` +
`GtkWindowControls` con `:minimize,maximize,close`). Clase de ventana:
`window.dbcontroler`.

Hyprland: el desenfoque lo pone el compositor; la ventana es translúcida
(opacidad 0,55 por defecto) y la clase Wayland es el app id. Reglas
recomendadas que el README documenta (no las instala la aplicación):

```ini
# hyprland.conf: el desenfoque se aplica a las zonas translúcidas.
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

(La regla `opacity … override` fija el multiplicador del compositor; la
translucidez propia la sigue poniendo el CSS de la aplicación.)

Con `tiled`/`maximized` se quitan los bordes redondeados. GNOME (Mutter
no desenfoca): al arrancar se mira `XDG_CURRENT_DESKTOP`; si no es
Hyprland (ni otro compositor con desenfoque conocido: KDE, Sway con
SwayFX), la opacidad por defecto es 0,92 para que se lea bien sobre
cualquier fondo. El tema sigue `gtk-application-prefer-dark-theme` y, si
el usuario elige «Sistema», el esquema de color del portal de
escritorio. Fuente: la de la interfaz del sistema para textos y una
monoespaciada («JetBrains Mono», «MesloLGS NF», `monospace`) para SQL y
la cuadrícula.

Colores con significado: entorno (verde desarrollo, amarillo pruebas,
rojo producción) en la barra superior de cada pestaña de conexión, en el
árbol y en un borde de 2 px de la ventana mientras la pestaña activa es
de producción; tipos de dato en la cuadrícula (números a la derecha en
`@peach`, NULL en cursiva `@faint`, booleanos con interruptor, JSON en
`@teal`).

### 5.3 Estructura de la ventana

```
┌ barra de título: logo · conexión activa (chip de entorno) · búsqueda global (Ctrl+K) · ⚙ · _ □ × ┐
├──────────────┬────────────────────────────────────────────────────────────────────┤
│ Navegador    │ Pestañas: [editor tienda ×] [clientes (datos) ×] [plan ×] …          │
│ (lateral)    │ ┌──────────────────────────────────────────────────────────────────┐ │
│ ▸ conexiones │ │ contenido de la pestaña                                          │ │
│   ▸ bases    │ └──────────────────────────────────────────────────────────────────┘ │
│    ▸ tablas  │ panel inferior plegable: Resultados · Mensajes · Historial · Plan    │
├──────────────┴────────────────────────────────────────────────────────────────────┤
│ barra de estado: transacción abierta [Confirmar][Deshacer] · filas · tiempo · conexión │
└──────────────────────────────────────────────────────────────────────────────────────┘
```

### 5.4 Pantallas y flujos

1. **Inicio** (sin conexiones abiertas): tarjetas de conexiones
   recientes con el color del entorno, «Nueva conexión», «Abrir archivo
   SQLite», «Importar de DBeaver» y consejos.
2. **Conexión nueva / editar** (diálogo de cristal en pasos): (a) elegir
   motor con iconos grandes; (b) servidor, puerto, base, usuario,
   contraseña (con «Guardar en el llavero») o archivo SQLite (con
   «Crear base nueva»); (c) seguridad: TLS, SSH, solo lectura; (d)
   aspecto: nombre, entorno, color, carpeta. «Probar» en cualquier paso
   (muestra versión y latencia). Validación en vivo con
   `PerfilConexion::validar`.
3. **Importar de DBeaver**: lista de lo encontrado con casillas, avisos
   por conexión, «Importar también las contraseñas» (desactivado, con
   explicación).
4. **Navegador** (lateral): árbol perezoso con `GtkListView` +
   `GtkTreeListModel` (conexión → base → esquema → carpetas por tipo →
   objetos), contadores, filas aproximadas y tamaño en gris, filtro
   incremental, menú contextual (ver datos, estructura, DDL, nueva
   consulta aquí, exportar, importar, vaciar, borrar, copiar nombre,
   diagrama). Arrastrar una tabla al editor inserta su nombre; al
   constructor, la añade. Todo lo que el árbol genera lleva el nombre
   completo del objeto (`CONTABILIDAD.dbo.X` en SQL Server: SELECT, copiar el
   nombre, arrastrar, vaciar, borrar, contar) y se ejecuta en su base; las
   confirmaciones dicen la base y, en producción, si es de otra base que la
   de la conexión, piden el nombre completo. Las carpetas recuerdan su
   base y su esquema («Tabla nueva» crea la tabla en ellos); en SQL Server
   la base de la conexión se marca «actual» y tiene su propio menú
   (consulta, asistente, constructor, diagrama, volcar, restaurar).
5. **Editor SQL**: GtkSourceView (resaltado por dialecto, números de
   línea, mapa, plegado) o GtkTextView si falta. Autocompletado
   (`GtkPopover` con lista y panel de documentación), subrayado de
   diagnósticos con tooltip y botón de arreglo, plantillas con Tab,
   formatear, ejecutar sentencia/selección/script, explicar
   (Ctrl+E muestra la explicación en un panel lateral), plan, historial,
   guardar script. Autoguardado de pestañas en `datos/editor/`.
   Barra superior: conexión y base de la pestaña (cambiables), modo
   transacción, límite de filas. Cada pestaña tiene su base (§4.17):
   el selector de conexión la enseña («ERP central · CONTABILIDAD») y otro
   desplegable la cambia; cada ejecución, plan, exportación o edición del
   resultado la pide a la sesión, así que un `USE` de otra pestaña no le
   afecta y uno de esta cambia la suya. El autocompletado, la validación y
   la explicación usan el catálogo de esa base (`ConexionUi::catalogo_de`;
   en MySQL y MariaDB, el del servidor visto desde esa base). Un editor
   abierto desde un objeto (Consulta SELECT, Consulta nueva de una base o
   un esquema, Ver la definición, DDL, diseñador, constructor, historial,
   scripts guardados, sesión restaurada) se abre en la base del objeto o
   en la que se guardó.
6. **Resultados**: un subpanel por conjunto; cuadrícula virtual
   (§7), recuento y tiempos, «Cargar 1000 más» / «Cargar todo», filtro
   rápido, ordenar por columna en memoria o en el servidor (si el
   resultado es completo, en memoria), copiar como TSV/CSV/JSON/INSERT,
   exportar, ver valor (panel lateral con JSON formateado, imagen si el
   binario lo es, texto largo), editar si el resultado sale de una tabla
   con clave.
7. **Datos de una tabla**: cuadrícula editable con filtro visual por
   columna (chips «país = ES» que generan WHERE), orden en servidor,
   paginación por cupo. Edición: celdas modificadas en `@yellow`,
   nuevas en `@green`, borradas tachadas en `@red`; «Revisar cambios»
   muestra `edicion::vista_previa` y «Guardar» aplica el lote; en
   producción pide confirmación escribiendo el nombre de la tabla si el
   lote borra filas. La pestaña de una tabla de otra base lleva la base en
   el título y la cabecera; sus datos, filtro, orden, «Cargar más», copia
   como INSERT y edición van a esa base; «Revisar los cambios» enseña la
   conexión, la base y la tabla completa.
8. **Estructura**: columnas, claves, índices, restricciones, disparadores
   y referencias en tarjetas; DDL con resaltado y botón copiar.
9. **Diseñador de tablas**: rejilla de columnas (nombre, tipo genérico o
   nativo, nulo, defecto, autoincremento, comentario), pestañas de
   claves, índices y comprobaciones; «Revisar cambios» enseña
   `ddl::alterar_tabla` con avisos y marca de destructivo.
10. **Diagrama** (ER): tablas del esquema como tarjetas con las FK como
    líneas; disposición automática por capas (algoritmo de Sugiyama
    sencillo) y arrastrable; exportar PNG/SVG.
11. **Constructor visual de consultas**: lienzo (`GtkDrawingArea` +
    tarjetas superpuestas en un `GtkFixed`) con las tablas; al soltar
    una tabla se crean las uniones por FK (línea con el tipo editable al
    hacer clic: interna, izquierda…); casillas de columnas en cada
    tarjeta; rejilla inferior (columna, alias, agregado, orden, filtro,
    visible); SQL generado en vivo debajo y sincronizado con el editor
    (si se edita el SQL y `desde_sql` puede, el lienzo se actualiza; si
    no, un aviso explica por qué). Las subconsultas son cajas con otro
    color, su resumen y los botones «Entrar», «Datos» y «Deshacer»; al
    entrar, una ruta de migas arriba permite volver y las rejillas de
    abajo pasan a ser las de ese nivel. Ctrl+clic elige cajas para
    «Agrupar en subconsulta». Cada columna lleva su marca de índice
    (PK, UQ, IX, ix) y las uniones sin índice se pintan discontinuas.
12. **Asistente guiado**: «Quiero [ver ▾] [campos ▾] de [tabla ▾] donde
    […] agrupado por […] ordenado por […] [10] primeros» con
    desplegables; arriba, una caja de texto libre que `interpretar`
    convierte en el formulario («Entendido: …», partes ignoradas en
    gris). Botones: «Ver SQL», «Abrir en el constructor», «Ejecutar».
13. **Plan de ejecución**: árbol de tarjetas de izquierda a derecha con
    barra de coste relativo, filas estimadas/reales, avisos en rojo y
    detalle al seleccionar; «Ver original».
14. **Importar** (asistente): archivo → muestra con tipos deducidos →
    tabla destino (existente o nueva con el diseñador) →
    correspondencia de columnas (arrastrar) → opciones → progreso e
    informe.
15. **Exportar**: formato, opciones, destino (`GtkFileDialog`), progreso.
16. **Volcar / restaurar**: objetos con casillas, opciones, progreso.
17. **Historial**: lista filtrable (conexión, texto, errores, favoritas)
    con reabrir en editor; **Scripts**: árbol por conexión.
18. **Ajustes**: tema (oscuro/claro/sistema), opacidad, fuente del
    editor, formato, validaciones activas, límite de filas por defecto,
    confirmaciones, tamaño de lote, memoria máxima de resultados.

### 5.5 Atajos

| Atajo | Acción |
|---|---|
| Ctrl+Intro | ejecutar la sentencia del cursor (o la selección) |
| Ctrl+Mayús+Intro | ejecutar el script entero |
| Ctrl+Mayús+E | plan de ejecución (Alt: con ANALYZE) |
| Ctrl+E | explicar la consulta en español |
| Esc (en ejecución) / Ctrl+. | cancelar |
| Ctrl+Espacio | autocompletar |
| Ctrl+Mayús+F | formatear |
| Ctrl+/ | comentar / descomentar |
| Ctrl+K | búsqueda global de objetos, scripts e historial |
| Ctrl+T / Ctrl+W | pestaña de editor nueva / cerrar pestaña |
| Ctrl+S | guardar script (en datos: guardar cambios) |
| Ctrl+Mayús+N | nueva conexión |
| Ctrl+B | mostrar u ocultar el navegador |
| Ctrl+J | mostrar u ocultar el panel inferior |
| Ctrl+H | historial |
| F5 | refrescar (árbol o datos) |
| Alt+Mayús+C / Alt+Mayús+R | confirmar / deshacer transacción |
| Ctrl+0 (en celda) | poner NULL |
| Supr (en fila) | marcar para borrar |
| Ctrl+Mayús+C | copiar celdas como TSV con cabecera |

### 5.6 Hilos en la GUI

El `Servicio` se crea al arrancar y vive en `App`. Todo lo que devuelve
`Pendiente`/`Ejecucion`/`Trabajo` se espera con
`glib::spawn_future_local`. Las preguntas (`EventoServicio::Pregunta`)
abren diálogos de cristal modales y responden por su `oneshot`. Los
cálculos pesados en memoria (ordenar millones de filas, validar scripts
de miles de líneas) van a `gio::spawn_blocking` o a un hilo propio.

### 5.7 Capturas (documentación y revisión)

Como en baksync (`captura.rs`, DISENO §22.8): `--captura` abre la
pantalla, espera (`DBCONTROLER_CAPTURA_ESPERA_MS`, 3500 por defecto),
dibuja la ventana justo después de un cuadro con `WidgetPaintable` y el
renderizador de GSK, guarda el PNG y termina. Para no tocar el
escritorio: `gtk4-broadwayd --address 127.0.0.1 :7 &` y
`GDK_BACKEND=broadway BROADWAY_DISPLAY=:7 dbcontroler --captura …`;
pararlo después. Los datos de las capturas salen de
`cargo run -p dbcontroler-gui --example datos_ejemplo -- <carpeta>`,
que crea una base SQLite de una tienda (clientes, productos, pedidos,
líneas) y otra de una biblioteca (libros, autores, socios, préstamos)
con datos inventados, y los perfiles que apuntan a ellas; se arranca con
`XDG_CONFIG_HOME`, `XDG_DATA_HOME` y `XDG_CACHE_HOME` dentro de esa
carpeta. `docs/capturas/*.png` solo llevan esos datos.

### 5.8 Estado de la implementación

Todas las pantallas de §5.4 están hechas, salvo lo indicado abajo. Los
añadidos y las diferencias con lo previsto son estos:

* **Asistente guiado** (`pantallas/asistente.rs`): frase libre arriba y
  formulario en cuatro tarjetas numeradas (tabla, qué saber, condiciones,
  presentación) con el estado de cada paso. Se ofrecen los campos de la
  tabla y de las tablas a un salto de clave foránea en cada sentido. Las
  condiciones a medio escribir no se usan (se avisa). A la derecha, la
  frase entendida (`describir`) y el SQL; abajo, el resultado.
* **Trabajos** (`pantallas/trabajos.rs`): importar (muestra en
  `gio::spawn_blocking`, correspondencia por nombre normalizado o por
  posición, saltar o parar ante errores, vaciar antes con confirmación),
  volcar y restaurar (en producción, escribir el nombre de la conexión).
  Exportar, importar, volcar y restaurar se siguen en una tarjeta
  flotante (`.dock`) con un anillo de progreso, cancelar e informe final.
  Entradas en el menú del navegador: «Importar datos…» y «Volcar a SQL…»
  en las tablas; «Volcar a un archivo SQL…» y «Restaurar desde un archivo
  SQL…» en las conexiones.
* **Importar**: la tabla destino debe existir; crear una tabla nueva desde
  el archivo (con el diseñador) queda pendiente.
* **Anchura mínima**: las barras de herramientas se desplazan en
  horizontal en vez de ensanchar la ventana, y el inicio y los ajustes
  pasan a una columna. La ventana cabe en 1024 px de ancho.
* **Capturas**: `DBCONTROLER_CAPTURA_TAMANO` (por defecto `1440x880`) fija
  el tamaño (la pantalla de broadway sin navegador mide 1024×768) y los
  avisos pasajeros se ocultan antes de dibujar
  (`DBCONTROLER_CAPTURA_AVISOS=1` los deja).

---

## 6. Seguridad

* **Contraseñas**: solo en el llavero (o preguntadas y en memoria como
  `Secreto`, que se borra al soltarse); nunca en `conexiones.toml`, el
  historial, los registros ni los mensajes de error. Los archivos de
  configuración se escriben con permisos 600 en carpetas 700.
* **Comprobación por sentencia**: aunque una petición vaya entera al
  servidor (filtro de la pestaña Datos), se divide para comprobar cada
  sentencia; el filtro y el plan admiten una sola. En SQL Server, como un
  lote no necesita punto y coma, cualquier palabra clave que modifique
  (`DELETE`, `DROP`, `EXEC`, `SELECT … INTO`…) cuenta en todo el texto.
  `set_config(…)` y `READ WRITE` se tratan como modificaciones. De los
  `SET` solo pasan sin confirmar (y en solo lectura) las variables de
  usuario y una lista cerrada de ajustes de sesión; nunca `SET PASSWORD`,
  `GLOBAL`/`PERSIST`, `… TRANSACTION` ni `default_transaction_read_only`.
  La comprobación se hace en el hilo del motor, no en el de la interfaz.
* **Historial**: los literales de `PASSWORD '…'`, `IDENTIFIED BY '…'` y
  `PASSWORD('…')` se guardan como `'***'`. La sesión del editor
  (`sesion.json`, permisos 600) guarda el texto tal cual lo escribió el
  usuario.
* **Llavero no disponible**: el perfil se guarda igual, con «preguntar al
  conectar», y se avisa. Con «preguntar», la contraseña escrita solo se
  usa para «Probar» y se borra la que hubiera en el llavero.
* **TLS**: el formulario avisa cuando el servidor no es local y el modo
  no verifica el certificado; la barra muestra «sin cifrar» o «cifrada
  sin verificar» para servidores remotos sin túnel SSH. Si en el modo
  «preferido» se ha conectado sin cifrar porque el servidor solo ofrece
  un TLS antiguo (§4.5.1), se avisa siempre, también en local: chip rojo
  «sin cifrar (el servidor solo ofrece un cifrado antiguo)» con la
  explicación, y al conectar un aviso que no bloquea (en producción, en
  rojo, más largo y en mayúsculas); «Probar conexión» lo dice debajo del
  resultado. Con «requerido» o «verificar», el error explica el motivo y
  las opciones. En SQL Server,
  los modos «verificar» no se desactivan con `TrustServerCertificate`.
  Al importar de DBeaver, `sslmode`, `useSSL`, `encrypt` y el manejador
  SSL se traducen al modo TLS; las propiedades del controlador JDBC que
  no son variables del servidor se omiten con un aviso.
* **SSH**: si `known_hosts` ya tiene una clave de otro algoritmo para el
  mismo servidor, no se pregunta como si fuera la primera vez: se avisa
  de posible suplantación y no se conecta.
* **Pánicos**: cada orden de una sesión se ejecuta con `catch_unwind`; un
  fallo de una biblioteca se convierte en error y la sesión sigue.
* **Producción**: color rojo permanente, confirmación de toda sentencia
  que modifique (diálogo que muestra la sentencia y la conexión), y para
  borrados masivos o DDL destructivo hay que escribir el nombre del
  objeto. Por defecto, las conexiones de producción importadas de
  DBeaver se abren con `autocommit = false`.
* **Consultas peligrosas** (cualquier entorno): UPDATE/DELETE sin WHERE,
  DROP, TRUNCATE → confirmación con el número aproximado de filas
  afectadas. La fachada repite la comprobación (`RequiereConfirmacion`)
  aunque la interfaz falle.
* **Solo lectura**: el perfil lo impone en la fachada y en la sesión del
  servidor.
* **Edición**: solo por clave completa y con parámetros; lote en
  transacción; si una sentencia no afecta exactamente a una fila, se
  deshace todo.
* **SQL generado**: identificadores citados con el dialecto, valores
  siempre como parámetros (los literales solo en vistas previas y
  exportaciones a archivo).
* **Transporte**: TLS verificable, túnel SSH con comprobación de huellas
  (una huella cambiada se rechaza siempre).
* **Al salir** con transacciones abiertas se pregunta (Confirmar /
  Deshacer / Cancelar).
* **DBeaver**: las contraseñas importadas van directas al llavero; se
  explica que DBeaver las guardaba con una clave pública.
* Nada de red salvo las conexiones configuradas; ninguna telemetría.

---

## 7. Rendimiento

* **Cuadrícula virtualizada**: `GtkColumnView` sobre un `GListModel`
  propio cuyo `n_items` es `TablaResultados::len()` y cuyo `item(i)`
  crea un objeto ligero (índice) solo para las filas visibles; las
  celdas se reciclan con `GtkSignalListItemFactory` y se pintan con
  `GtkInscription` (texto de una línea sin `PangoLayout` completo).
  Coste en memoria: ~40 bytes por celda + textos; 1 M filas × 10
  columnas ≈ 400 MB + textos. Límite configurable (por defecto 1 GB):
  al superarlo se cierra el cupo y se ofrece exportar.
* **Ancho de columnas**: se calcula con las primeras 200 filas.
* **Streaming**: lotes de 500 filas; el canal acotado (32 lotes) frena al
  controlador si la GUI va detrás; la GUI añade lotes en un idle para no
  bloquear el cuadro.
* **Cupo**: el editor pide 1000 filas; «Cargar todo» quita el límite.
* **Árbol**: carga perezosa por nivel; el catálogo completo se pide en
  la sesión de metadatos y se guarda en caché en disco.
* **Editor**: análisis y validación con espera (300 ms) y en hilo aparte
  para scripts de más de 200 KB.
* Objetivos: primera fila en pantalla < 50 ms tras llegar del servidor;
  desplazamiento a 60 fps con 5 M filas; autocompletado < 5 ms con
  5000 tablas.

---

## 8. Pruebas

* Unitarias en cada módulo (las de este esqueleto: dialecto, catálogo,
  tokenizador, formato, errores, edición, perfiles, rutas, cupo,
  resultados, llavero en memoria, fachada).
* Objetos de otra base (§4.17): `dbcontroler-sql/tests/bases.rs`
  (SQL de los cuatro dialectos con base, el caso de una conexión SQL
  Server en master y la tabla CONTABILIDAD.dbo.Cola_Envios; validación,
  autocompletado, explicación y constructor con nombres de tres partes;
  homónimas en varios esquemas; tabla fuera de la ruta de búsqueda;
  diseñador de SQL Server en otra base con un nombre con punto),
  `edicion::tests::edicion_de_una_tabla_de_otra_base`, los nombres de
  lectura y de archivo del volcado, el plan de SQL Server con la base,
  `tests/sqlite.rs::bases_adjuntas_en_todas_las_sesiones` y
  `dbcontroler-motor/tests/bases.rs` (`#[ignore]`, con una segunda base
  `prueba_otra` que crea `scripts/servidores-prueba.sh`): en MariaDB, dos
  bases con una tabla del mismo nombre (base de cada petición, `USE`
  escrito de tres formas, edición de filas, metadatos, recuento,
  exportar, volcar y restaurar en otra base, reconexión, historial, base
  inexistente); en PostgreSQL, dos bases (además, la sesión de metadatos
  tras desplegar la otra base, el catálogo, el DDL, la transacción abierta)
  y dos esquemas con la misma tabla (edición y volcado).
* `dbcontroler-motor`: 68 pruebas unitarias (clasificación de los fallos
  TLS y de red y reserva sin cifrar, valores, comparación y
  vista en memoria, plan de los cuatro formatos, transferencia CSV, JSON,
  JSON por líneas, Excel e INSERT, historial, scripts y papelera,
  DBeaver con credenciales cifradas, huellas SSH, división y
  clasificación, numeric binario de PostgreSQL, conversión de tipos y DDL
  de SQL Server, seguridad de la fachada…) y archivos de
  integración:
  * `tests/sqlite.rs` (siempre): ejecución y tipos, cupo, cancelación con
    `sqlite3_interrupt`, tiempo límite, transacciones (explícitas,
    implícitas, solo lectura), edición con RETURNING y bloqueo
    optimista, introspección completa, DDL, catálogo, plan, y la fachada
    entera con perfiles y el llavero simulado (exportar, importar con
    filas saltadas, volcar, restaurar en otra base, historial,
    producción, reconectar, pregunta de contraseña).
  * `tests/streaming.rs` (siempre): un millón de filas de SQLite por un
    canal de 4 lotes; el pico de memoria no crece más de 64 MiB.
  * `tests/servidores.rs`: pruebas `#[ignore]` contra servidores reales
    configurados con `DBC_TEST_MYSQL`, `DBC_TEST_PG` y `DBC_TEST_MSSQL`
    (URLs `motor://usuario:clave@127.0.0.1:puerto/base`): tipos raros
    (con y sin parámetros), introspección y DDL (en PostgreSQL el DDL
    reconstruido se vuelve a ejecutar), un millón de filas en streaming,
    cancelación, tiempo límite, transacciones, edición, plan y la fachada
    (exportar, importar, volcar y restaurar). Se lanzan con
    `cargo test -p dbcontroler-motor -- --ignored`. Pasan contra
    MariaDB 11.8 y PostgreSQL 18; las de SQL Server no se han podido
    ejecutar (no hay servidor).
  * `tests/tls.rs`: TLS al conectar. Sin servidor, un puerto cerrado da
    `Inalcanzable` en los tres motores de red. Con `#[ignore]` y las
    instancias de TLS antiguo (`DBC_TEST_MYSQL_TLS_ANTIGUO`,
    `DBC_TEST_PG_TLS_ANTIGUO`, que solo aceptan TLS 1.2 con AES256-SHA):
    «preferido» conecta sin cifrar con la marca (también tras cambiar de
    base en PostgreSQL y en «Probar»), «requerido» y «verificar» fallan con
    `NegociacionTls` y el mensaje nuevo, y con contraseña errónea
    «preferido» acaba en `Autenticacion` y «requerido» en `NegociacionTls`.
    Con los servidores normales (TLS moderno): «preferido» y «requerido»
    van cifrados. Los intentos se cuentan con un intermediario TCP propio
    en 127.0.0.1 delante del servidor: con TLS moderno, una contraseña
    errónea o una base inexistente son un solo intento en «preferido» y
    «requerido»; con TLS antiguo, «requerido» y «verificar» son un solo
    intento (con la contraseña buena o la errónea) y «preferido», dos (el
    de TLS y uno sin cifrar). Ningún error contiene la contraseña.
* `scripts/servidores-prueba.sh arrancar|arrancar-tls-antiguo|parar`:
  genera con openssl una autoridad y un certificado autofirmados en la
  carpeta temporal y arranca las instancias normales con TLS moderno;
  `arrancar-tls-antiguo` añade una MariaDB (53307, `--tls-version=TLSv1.2
  --ssl-cipher=AES256-SHA`) y un PostgreSQL (55433,
  `ssl_min_protocol_version` y `ssl_max_protocol_version` = `TLSv1.2`,
  `ssl_ciphers = 'AES256-SHA'`) con los que rustls no llega a un acuerdo.
  Instancias privadas de
  MariaDB (`mariadb-install-db --no-defaults`, `mariadbd --no-defaults`)
  y PostgreSQL (`initdb`, `pg_ctl -o "-k <dir> -p <puerto>"`) en una
  carpeta de `/tmp` (el perfil de AppArmor de `mariadbd` en Ubuntu no
  deja usar `/run/user` ni la carpeta personal), solo en 127.0.0.1 y
  puertos altos (53306, 55432). Comprobado con MariaDB 11.8 y
  PostgreSQL 18: arrancan, aceptan conexiones y se paran sin dejar nada.
  SQL Server no tiene paquete para esta Ubuntu ni hay docker: sus
  pruebas quedan preparadas con `DBC_TEST_MSSQL`.
* Nunca se usan las bases de datos del equipo ni de la red.
* Pruebas de propiedades de `sql` (generador pseudoaleatorio propio, sin
  dependencias): `desde_sql(generar_sql(m)) == m` y el SQL se vuelve a
  generar igual (2000 modelos, cinco dialectos), `dividir_sentencias`
  conserva el texto, `tokenizar_tolerante` cubre siempre el texto,
  `formatear` no cambia los tokens significativos, los rangos de la
  validación caen siempre en límites de carácter y el SQL del asistente se
  analiza bien y valida sin errores en los cinco dialectos.

---

## 9. Empaquetado

`empaquetado/construir-deb.sh` (adaptado del de baksync: compila con
`--remap-path-prefix`, sin símbolos, en `target/deb`, y se niega a
empaquetar si el binario lleva rutas de la máquina) genera
`target/paquetes/dbcontroler_<versión>_amd64.deb` con el binario, el
`.desktop`, el icono, la página de manual (`empaquetado/dbcontroler.1`),
el README, este diseño y el `copyright`. Si no hay
`libgtksourceview-5-dev` (o con `SIN_SOURCEVIEW=1`) compila sin
GtkSourceView y no añade su dependencia. `empaquetado/instalar-local.sh`
instala lo mismo en `~/.local` sin administrador (`--desinstalar` lo
quita sin tocar los datos).

---

## 10. División del trabajo

Dos equipos en paralelo; cada uno es dueño de sus archivos y solo toca
los del otro de acuerdo con él.

### Equipo A — motor (`crates/dbcontroler-motor`)

Orden propuesto:

1. `motores/sqlite.rs` completo (sin servidor: prueba de referencia del
   contrato `Sesion`), conversión de tipos, `ejecutar` con lotes, cupo,
   cancelación y varios conjuntos.
2. `fachada.rs` (tareas por sesión, comprobaciones de seguridad),
   `secretos::LlaveroSistema`, `historial.rs`.
3. `motores/postgres.rs` y `motores/mysql.rs` (MariaDB incluida) con
   `scripts/servidores-prueba.sh`.
4. `introspeccion` completa en los cuatro, `a_catalogo`, `ddl`.
5. `plan.rs`, `edicion` (`Sesion::aplicar`), `resultado::aplicar_vista`,
   `Valor::{desde_texto, comparar}`.
6. `transferencia.rs`, `volcado.rs`, `dbeaver.rs`, `ssh.rs`, TLS.
7. `motores/sqlserver.rs` (pruebas con `DBC_TEST_MSSQL` cuando haya
   servidor).

Estado: los siete pasos están hechos (sin `todo!()` ni `allow` de
esqueleto). Ver §4.16 y §8.

### Equipo B — asistente SQL (`crates/dbcontroler-sql`)

1. `lexico::{tokenizar_tolerante, dividir_sentencias}` (lo necesita el
   equipo A en el paso 1: entregar primero, con pruebas de `DELIMITER`,
   `GO` y `$$`).
2. `validacion::clasificar` (lo usa la fachada) y `validar`.
3. `completado`, `dialecto::{palabras_clave, funciones}`.
4. `constructor` (generar y desde SQL), `asistente`.
5. `ddl`, `explicacion`, `errores::traducir`, `plantillas`,
   `formato::{en_una_linea, comas_al_principio}`.

Estado: los cinco pasos están hechos y probados (sin `todo!()` en el
paquete). Los añadidos a la API pública están marcados como «nuevo» en §3;
ninguna firma acordada ha cambiado.

### Fase siguiente — interfaz (`crates/dbcontroler-gui`)

Cuando la fachada y el controlador SQLite funcionen: estructura y
estilo (copiados de baksync), navegador, editor y cuadrícula; después
el resto de pantallas en el orden de §5.4, con capturas de cada una.

Estado: hecha. Ver §5.8.

### Reglas de convivencia

* Cada equipo quita los `todo!()` solo de sus archivos; al terminar un
  módulo, quita el `allow` si ya no hace falta en su paquete.
* Un cambio de firma pública: actualizar `docs/DISENO.md` en el mismo
  cambio y avisar. Añadir funciones o variantes `#[non_exhaustive]` no
  rompe a nadie.
* Las dependencias nuevas siguen §2.1 (fechas, rustc 1.93, licencias) y
  se declaran en `[workspace.dependencies]`.
* La verificación de §2.2 debe pasar siempre.

---

## 11. Decisiones abiertas y riesgos

* **Cancelación en SQL Server**: tiberius no expone el paquete
  `attention`. Implementado: `KILL <spid>` desde otra conexión (requiere
  `ALTER ANY CONNECTION`; si falla, se sigue) y la sesión se vuelve a abrir
  en la misma base. Una transacción abierta se pierde y se avisa con un
  `EventoEjecucion::Mensaje`.
* **NOTICE de PostgreSQL y PRINT de SQL Server**: sqlx 0.8 y tiberius 0.13
  solo los mandan a su registro; no llegan como `Mensaje`. Se acepta como
  limitación.
* **Transacción abierta en MySQL**: no hay variable que lo diga
  (`INNODB_TRX` no tiene fila hasta que la transacción toca datos), así
  que se deduce de la sentencia (`BEGIN`, `COMMIT`, DDL con confirmación
  implícita). MariaDB usa `@@in_transaction`.
* **SQL Server sin servidor de pruebas**: el controlador está probado con
  pruebas unitarias (conversión de tipos, SQL generado, DDL) y tiene
  pruebas `#[ignore]` completas con `DBC_TEST_MSSQL`, que no se han podido
  ejecutar.
* **Esquema de la pestaña en PostgreSQL**: la pestaña recuerda su base,
  no su `search_path`. Un `SET search_path` es de la sesión (compartida
  por las pestañas de la conexión) y el catálogo conserva la ruta con la
  que se leyó; para no depender de ello, el autocompletado califica las
  tablas con el mismo nombre en varios esquemas y todo lo que genera la
  interfaz va calificado.
* **Arrastrar a otra conexión**: soltar una tabla en un editor de otra
  conexión inserta su nombre tal cual (con la base en SQL Server).
* **Errores de tabla inexistente**: la sugerencia busca parecidos en el
  catálogo de la base de la pestaña y, en SQL Server y MySQL, recuerda que
  la tabla puede ser de otra base (calificarla o cambiar la base de la
  pestaña); no busca en las demás bases.
* **sqlx 0.9** exige rustc 1.94: se queda en 0.8.6 hasta actualizar el
  compilador.
* **aws-lc-rs** entra por tiberius: aumenta el tiempo de compilación;
  revisar si una versión futura de tiberius permite elegir `ring`.
* **GtkSourceView** depende de `libgtksourceview-5-dev` al compilar; sin
  ella (`--no-default-features`), editor con GtkTextView y resaltado
  propio con `lexico::tokenizar`.
* **Excel**: exportar con `rust_xlsxwriter` e importar con `calamine`;
  ambos en la característica `excel` (activa por defecto).
