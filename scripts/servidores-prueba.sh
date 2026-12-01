#!/usr/bin/env bash
# Arranca instancias PRIVADAS de MariaDB y PostgreSQL para las pruebas de
# dbcontroler-motor, como usuario normal:
#   * datos en una carpeta temporal (se borra al parar),
#   * solo en 127.0.0.1 y en sockets propios, en puertos altos,
#   * sin tocar los servicios del sistema ni /etc.
#
# Uso:
#   source scripts/servidores-prueba.sh arrancar   # exporta DBC_TEST_MYSQL y DBC_TEST_PG
#   cargo test -p dbcontroler-motor -- --ignored
#   scripts/servidores-prueba.sh parar
#
# Las instancias normales tienen TLS moderno (TLS 1.2 y 1.3, certificados
# autofirmados generados con openssl en la carpeta temporal).
#
# Con «arrancar-tls-antiguo» se arrancan además dos instancias que solo
# aceptan TLS 1.2 con el cifrado CBC AES256-SHA, que rustls no admite (igual
# que un MySQL 5.x con yaSSL o un servidor con TLS 1.0): exporta
# DBC_TEST_MYSQL_TLS_ANTIGUO y DBC_TEST_PG_TLS_ANTIGUO para tests/tls.rs.
#
# Puertos: DBC_PUERTO_MARIADB (53306), DBC_PUERTO_PG (55432) y, las de TLS
# antiguo, DBC_PUERTO_MARIADB_ANTIGUO (53307) y DBC_PUERTO_PG_ANTIGUO (55433).
# Carpeta: DBC_SERVIDORES (por defecto /tmp/dbcontroler-pruebas-<uid>).

set -u
# En /tmp: el perfil de AppArmor de mariadbd en Ubuntu no deja escribir en
# /run/user ni en la carpeta personal.
BASE="${DBC_SERVIDORES:-/tmp/dbcontroler-pruebas-$(id -u)}"
P_MARIA="${DBC_PUERTO_MARIADB:-53306}"
P_PG="${DBC_PUERTO_PG:-55432}"
P_MARIA_ANTIGUO="${DBC_PUERTO_MARIADB_ANTIGUO:-53307}"
P_PG_ANTIGUO="${DBC_PUERTO_PG_ANTIGUO:-55433}"
# Lo que rustls no acepta: TLS 1.2 solo con un cifrado CBC sin AEAD.
CIFRADO_ANTIGUO="AES256-SHA"

# Autoridad y certificado del servidor (127.0.0.1 y localhost), autofirmados.
certificados() {
    local c="$BASE/certs"
    [ -f "$c/servidor.pem" ] && return 0
    command -v openssl >/dev/null 2>&1 || { echo "openssl no está instalado: sin TLS"; return 1; }
    mkdir -p "$c"
    (
        cd "$c" || exit 1
        openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=DBcontroler CA de prueba" \
            -keyout ca.key -out ca.pem 2>/dev/null &&
        openssl req -newkey rsa:2048 -nodes -subj "/CN=127.0.0.1" -keyout servidor.key -out servidor.csr 2>/dev/null &&
        printf 'subjectAltName=IP:127.0.0.1,DNS:localhost\n' > ext.cnf &&
        openssl x509 -req -in servidor.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 2 \
            -extfile ext.cnf -out servidor.pem 2>/dev/null
    ) || { echo "no se pudieron generar los certificados"; return 1; }
    chmod 600 "$c"/*.key
}

# arrancar_mariadb <carpeta> <puerto> [opciones de mariadbd…]
arrancar_mariadb() {
    command -v mariadbd >/dev/null 2>&1 || [ -x /usr/sbin/mariadbd ] || { echo "mariadbd no está instalado: se omite"; return 2; }
    local d="$BASE/$1" puerto="$2"
    shift 2
    mkdir -p "$d/datos"
    if [ ! -d "$d/datos/mysql" ]; then
        mariadb-install-db --no-defaults --datadir="$d/datos" --auth-root-authentication-method=normal \
            --skip-test-db >"$d/instalacion.log" 2>&1 || { echo "falló mariadb-install-db (ver $d/instalacion.log)"; return 1; }
    fi
    "$(command -v mariadbd || echo /usr/sbin/mariadbd)" --no-defaults --datadir="$d/datos" \
        --bind-address=127.0.0.1 --port="$puerto" --socket="$d/mysqld.sock" \
        --pid-file="$d/mysqld.pid" --log-error="$d/error.log" --skip-networking=0 "$@" &
    for _ in $(seq 1 50); do [ -S "$d/mysqld.sock" ] && break; sleep 0.2; done
    [ -S "$d/mysqld.sock" ] || { echo "MariaDB no arrancó (ver $d/error.log)"; return 1; }
    mariadb --no-defaults -S "$d/mysqld.sock" -u root <<SQL
CREATE DATABASE IF NOT EXISTS prueba;
CREATE DATABASE IF NOT EXISTS prueba_otra;
CREATE USER IF NOT EXISTS 'prueba'@'127.0.0.1' IDENTIFIED BY 'prueba';
GRANT ALL ON prueba.* TO 'prueba'@'127.0.0.1';
GRANT ALL ON prueba_otra.* TO 'prueba'@'127.0.0.1';
SQL
}

# arrancar_postgres <carpeta> <puerto> [opciones -c de postgres…]
arrancar_postgres() {
    local bin
    bin=$(ls -d /usr/lib/postgresql/*/bin 2>/dev/null | sort -V | tail -1)
    [ -n "$bin" ] || { echo "PostgreSQL no está instalado: se omite"; return 2; }
    local d="$BASE/$1" puerto="$2"
    shift 2
    mkdir -p "$d"
    if [ ! -f "$d/datos/PG_VERSION" ]; then
        echo prueba > "$d/clave"
        "$bin/initdb" -D "$d/datos" -U prueba --pwfile="$d/clave" -A scram-sha-256 >"$d/initdb.log" 2>&1 \
            || { echo "falló initdb (ver $d/initdb.log)"; return 1; }
    fi
    "$bin/pg_ctl" -D "$d/datos" -l "$d/servidor.log" -w \
        -o "-k $d -p $puerto -c listen_addresses=127.0.0.1 $*" start >/dev/null \
        || { echo "PostgreSQL no arrancó (ver $d/servidor.log)"; return 1; }
    PGPASSWORD=prueba "$bin/psql" -h "$d" -p "$puerto" -U prueba -d postgres -qc "CREATE DATABASE prueba" 2>/dev/null || true
    # Una segunda base para las pruebas de objetos de otra base (tests/bases.rs).
    PGPASSWORD=prueba "$bin/psql" -h "$d" -p "$puerto" -U prueba -d postgres -qc "CREATE DATABASE prueba_otra" 2>/dev/null || true
}

# Opciones TLS de cada motor (vacías si no hay certificados).
tls_mariadb() {
    [ -f "$BASE/certs/servidor.pem" ] || return 0
    echo "--ssl-cert=$BASE/certs/servidor.pem --ssl-key=$BASE/certs/servidor.key --ssl-ca=$BASE/certs/ca.pem"
}
tls_postgres() {
    [ -f "$BASE/certs/servidor.pem" ] || return 0
    echo "-c ssl=on -c ssl_cert_file=$BASE/certs/servidor.pem -c ssl_key_file=$BASE/certs/servidor.key"
}

arrancar() {
    certificados
    # shellcheck disable=SC2046
    if arrancar_mariadb mariadb "$P_MARIA" $(tls_mariadb); then
        export DBC_TEST_MYSQL="mysql://prueba:prueba@127.0.0.1:$P_MARIA/prueba"
        echo "MariaDB en 127.0.0.1:$P_MARIA"
    fi
    # shellcheck disable=SC2046
    if arrancar_postgres postgres "$P_PG" $(tls_postgres); then
        export DBC_TEST_PG="postgres://prueba:prueba@127.0.0.1:$P_PG/prueba"
        echo "PostgreSQL en 127.0.0.1:$P_PG"
    fi
}

arrancar_tls_antiguo() {
    certificados || return 1
    # shellcheck disable=SC2046
    if arrancar_mariadb mariadb-tls-antiguo "$P_MARIA_ANTIGUO" $(tls_mariadb) \
        --tls-version=TLSv1.2 --ssl-cipher="$CIFRADO_ANTIGUO"; then
        export DBC_TEST_MYSQL_TLS_ANTIGUO="mysql://prueba:prueba@127.0.0.1:$P_MARIA_ANTIGUO/prueba"
        echo "MariaDB con TLS antiguo en 127.0.0.1:$P_MARIA_ANTIGUO"
    fi
    # shellcheck disable=SC2046
    if arrancar_postgres postgres-tls-antiguo "$P_PG_ANTIGUO" $(tls_postgres) \
        -c ssl_min_protocol_version=TLSv1.2 -c ssl_max_protocol_version=TLSv1.2 -c ssl_ciphers="$CIFRADO_ANTIGUO"; then
        export DBC_TEST_PG_TLS_ANTIGUO="postgres://prueba:prueba@127.0.0.1:$P_PG_ANTIGUO/prueba"
        echo "PostgreSQL con TLS antiguo en 127.0.0.1:$P_PG_ANTIGUO"
    fi
}

parar_mariadb() {
    local d="$BASE/$1"
    [ -f "$d/mysqld.pid" ] || return 0
    local pid
    pid="$(cat "$d/mysqld.pid")"
    # Primero con SHUTDOWN por el socket propio: el perfil de AppArmor de
    # mariadbd puede rechazar las señales de otros procesos.
    mariadb --no-defaults -S "$d/mysqld.sock" -u root -e "SHUTDOWN" 2>/dev/null \
        || kill "$pid" 2>/dev/null
    for _ in $(seq 1 60); do [ -e "/proc/$pid" ] || break; sleep 0.5; done
    if [ -e "/proc/$pid" ]; then
        echo "MariaDB (pid $pid) no se ha parado; no se borra $BASE" >&2
        return 1
    fi
}

parar_postgres() {
    local bin
    bin=$(ls -d /usr/lib/postgresql/*/bin 2>/dev/null | sort -V | tail -1)
    if [ -n "$bin" ] && [ -f "$BASE/$1/datos/postmaster.pid" ]; then
        "$bin/pg_ctl" -D "$BASE/$1/datos" -m fast stop >/dev/null
    fi
}

parar() {
    parar_mariadb mariadb || return 1
    parar_mariadb mariadb-tls-antiguo || return 1
    parar_postgres postgres
    parar_postgres postgres-tls-antiguo
    rm -rf "$BASE"
    unset DBC_TEST_MYSQL DBC_TEST_PG DBC_TEST_MYSQL_TLS_ANTIGUO DBC_TEST_PG_TLS_ANTIGUO
    echo "servidores parados"
}

# Los sockets unix admiten rutas de 107 bytes como mucho.
if [ "${#BASE}" -gt 70 ]; then
    echo "La carpeta $BASE es demasiado larga para los sockets; use DBC_SERVIDORES=<ruta corta>." >&2
    exit 1
fi

case "${1:-}" in
    arrancar) mkdir -p "$BASE"; chmod 700 "$BASE"; arrancar ;;
    arrancar-tls-antiguo) mkdir -p "$BASE"; chmod 700 "$BASE"; arrancar_tls_antiguo ;;
    parar) parar ;;
    *) echo "uso: $0 arrancar|arrancar-tls-antiguo|parar"; exit 2 ;;
esac
