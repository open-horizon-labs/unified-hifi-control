#!/bin/sh
CONF=/etc/config/qpkg.conf
QPKG_NAME="unified-hifi-control"
QPKG_ROOT=`/sbin/getcfg $QPKG_NAME Install_Path -f ${CONF}`

export QPKG_ROOT
export QPKG_NAME
export SHELL=/bin/sh
export LC_ALL=en_US.UTF-8
export USER=admin
export LANG=en_US.UTF-8
export LC_CTYPE=en_US.UTF-8
export HOME=$QPKG_ROOT
# UHC reads and validates hiphi.env in this directory itself. Exporting the
# saved pairing would turn it into an administrator override and block reset
# from Settings after the first restart.
export UHC_CONFIG_DIR=${UHC_CONFIG_DIR:-${QPKG_ROOT}/config}
export PATH=$QPKG_ROOT:$PATH

export PIDF=${QPKG_ROOT}/unified-hifi-control.pid
export UHC_LOG_DIR=${UHC_LOG_DIR:-${QPKG_ROOT}/logs}
export LAUNCH_LOG=${QPKG_ROOT}/unified-hifi-control-launcher.log

# Configuration contains server-side credentials and persistent-operation backups.
# Do not let a permissive NAS-wide umask make newly-created package state readable
# by other local users.
umask 077

# A PID file is only a hint: after a crash or reboot its numeric PID can be reused by an
# unrelated process. Refuse to signal unless /proc still identifies the package binary.
is_our_pid() {
    PID_TO_CHECK=$1
    case "$PID_TO_CHECK" in
        ''|*[!0-9]*) return 1 ;;
    esac
    [ "$PID_TO_CHECK" -gt 1 ] 2>/dev/null || return 1
    kill -0 "$PID_TO_CHECK" 2>/dev/null || return 1
    EXPECTED_EXE=$(readlink -f "${QPKG_ROOT}/unified-hifi-control" 2>/dev/null) || return 1
    ACTUAL_EXE=$(readlink -f "/proc/${PID_TO_CHECK}/exe" 2>/dev/null) || return 1
    [ -n "$EXPECTED_EXE" ] && [ "$ACTUAL_EXE" = "$EXPECTED_EXE" ]
}

case "$1" in
  start)
    ENABLED=$(/sbin/getcfg $QPKG_NAME Enable -u -d FALSE -f $CONF)
    if [ "$ENABLED" != "TRUE" ]; then
        echo "$QPKG_NAME is disabled."
        exit 1
    fi

    cd "$QPKG_ROOT" || { echo "Failed to cd to $QPKG_ROOT"; exit 1; }

    # UHC owns daily rotation inside UHC_LOG_DIR. This small launcher file is
    # truncated on each start and captures only failures before logging starts.
    "${QPKG_ROOT}/unified-hifi-control" > "$LAUNCH_LOG" 2>&1 &
    echo $! > "$PIDF"

    echo "$QPKG_NAME started."
    ;;

  stop)
    # Kill by PID file first
    if [ -e "$PIDF" ]; then
        PID=$(cat "$PIDF")
        if is_our_pid "$PID"; then
            # Graceful shutdown first, then force if needed
            kill "$PID" 2>/dev/null
            sleep 2
            # Re-check identity: the original process may have exited and the PID may already
            # have been reused during the grace period.
            is_our_pid "$PID" && kill -9 "$PID" 2>/dev/null
        fi
        rm -f "$PIDF"
    fi

    echo "$QPKG_NAME stopped."
    ;;

  restart)
    $0 stop
    $0 start
    ;;

  status)
    if [ -f "$PIDF" ] && is_our_pid "$(cat "$PIDF")"; then
        echo "$QPKG_NAME is running."
        exit 0
    else
        echo "$QPKG_NAME is stopped."
        exit 1
    fi
    ;;

  *)
    echo "Usage: $0 {start|stop|restart|status}"
    exit 1
esac

exit 0
