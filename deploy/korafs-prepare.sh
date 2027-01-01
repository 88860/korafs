#!/bin/sh
set -eu

KORAFS_USER="${KORAFS_USER:-korafs}"
KORAFS_HOME="${KORAFS_HOME:-/opt/korafs}"
KORAFS_CONFIG="${KORAFS_CONFIG:-${KORAFS_HOME}/config.yaml}"
KORAFS_SYS_PREFIX="${KORAFS_SYS_PREFIX:-}"
KORAFS_SKIP_AUTO_DEPS="${KORAFS_SKIP_AUTO_DEPS:-0}"

SYNO_DIR="${KORAFS_SYS_PREFIX}/usr/syno"
XUNLEI_PKG_DIR="${KORAFS_SYS_PREFIX}/var/packages/pan-xunlei-com"
SYNO_CONF="${KORAFS_SYS_PREFIX}/etc/synoinfo.conf"

# 1. 全新系统自动补齐运行依赖：ffmpeg/ffprobe（缩略图与 HLS 转码）和 7z（压缩/解压）
if [ "${KORAFS_SKIP_AUTO_DEPS}" != "1" ] && [ "$(id -u)" -eq 0 ]; then
  need_ffmpeg=0
  need_7z=0
  if ! command -v ffmpeg >/dev/null 2>&1 || ! command -v ffprobe >/dev/null 2>&1; then
    need_ffmpeg=1
  fi
  if ! command -v 7z >/dev/null 2>&1 && ! command -v 7zz >/dev/null 2>&1 && ! command -v 7za >/dev/null 2>&1; then
    need_7z=1
  fi
  if [ "${need_ffmpeg}" -eq 1 ] || [ "${need_7z}" -eq 1 ]; then
    if command -v apt-get >/dev/null 2>&1; then
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -qq >/dev/null 2>&1 || true
      if [ "${need_ffmpeg}" -eq 1 ]; then
        apt-get install -y -qq --no-install-recommends ffmpeg >/dev/null 2>&1 || true
      fi
      if [ "${need_7z}" -eq 1 ]; then
        apt-get install -y -qq --no-install-recommends 7zip >/dev/null 2>&1 \
          || apt-get install -y -qq --no-install-recommends p7zip-full >/dev/null 2>&1 \
          || true
      fi
    elif command -v dnf >/dev/null 2>&1; then
      if [ "${need_ffmpeg}" -eq 1 ]; then
        dnf install -y -q ffmpeg >/dev/null 2>&1 || true
      fi
      if [ "${need_7z}" -eq 1 ]; then
        dnf install -y -q p7zip p7zip-plugins >/dev/null 2>&1 || true
      fi
    elif command -v yum >/dev/null 2>&1; then
      if [ "${need_ffmpeg}" -eq 1 ]; then
        yum install -y -q ffmpeg >/dev/null 2>&1 || true
      fi
      if [ "${need_7z}" -eq 1 ]; then
        yum install -y -q p7zip p7zip-plugins >/dev/null 2>&1 || true
      fi
    elif command -v apk >/dev/null 2>&1; then
      if [ "${need_ffmpeg}" -eq 1 ]; then
        apk add --no-cache ffmpeg >/dev/null 2>&1 || true
      fi
      if [ "${need_7z}" -eq 1 ]; then
        apk add --no-cache 7zip >/dev/null 2>&1 || true
      fi
    fi
  fi
fi

# 2. 创建数据目录与迅雷 DSM 兼容目录（不跟随软链接、不以 root 执行递归 chown）
ensure_dir_no_symlink() {
  _d="${1%/}"
  [ -n "${_d}" ] || _d="/"
  [ ! -L "${_d}" ] || return 1
  [ -d "${_d}" ] && return 0
  _p="$(dirname "${_d}")"
  if [ "${_p}" != "${_d}" ] && [ ! -e "${_p}" ]; then
    ensure_dir_no_symlink "${_p}" || return 1
  fi
  [ ! -L "${_p}" ] || return 1
  mkdir "${_d}"
}

for _top in \
  "${KORAFS_HOME}" \
  "${KORAFS_SYS_PREFIX}/etc" \
  "${SYNO_DIR}/synoman/webman/modules" \
  "${XUNLEI_PKG_DIR}"; do
  ensure_dir_no_symlink "${_top}" || true
done

if [ ! -e "${SYNO_CONF}" ] && [ ! -L "${SYNO_CONF}" ]; then
  cat <<'EOF' > "${SYNO_CONF}"
unique="synology_geminilake_920+"
model="DS920+"
upnpmodelname="KoraFS"
company_title="KoraFS"
EOF
fi

if id "${KORAFS_USER}" >/dev/null 2>&1; then
  for _p in \
    "${KORAFS_HOME}" \
    "${SYNO_DIR}/synoman/webman/modules" \
    "${XUNLEI_PKG_DIR}" \
    "${SYNO_CONF}"; do
    if [ -e "${_p}" ] && [ ! -L "${_p}" ]; then
      chown -h "${KORAFS_USER}:${KORAFS_USER}" "${_p}" 2>/dev/null || true
    fi
  done
  if [ "$(id -u)" -eq 0 ]; then
    _uid="$(id -u "${KORAFS_USER}")"
    _gid="$(id -g "${KORAFS_USER}")"
    if command -v setpriv >/dev/null 2>&1; then
      setpriv --reuid="${_uid}" --regid="${_gid}" --clear-groups -- mkdir -p \
        "${KORAFS_HOME}/data" \
        "${KORAFS_HOME}/.config" \
        "${KORAFS_HOME}/.local/bin" \
        "${KORAFS_HOME}/.cache" \
        "${XUNLEI_PKG_DIR}/target/bin" \
        "${XUNLEI_PKG_DIR}/target/var" \
        "${XUNLEI_PKG_DIR}/target/ui" 2>/dev/null || true
    else
      su -s /bin/sh "${KORAFS_USER}" -c 'mkdir -p "$@"' _ \
        "${KORAFS_HOME}/data" \
        "${KORAFS_HOME}/.config" \
        "${KORAFS_HOME}/.local/bin" \
        "${KORAFS_HOME}/.cache" \
        "${XUNLEI_PKG_DIR}/target/bin" \
        "${XUNLEI_PKG_DIR}/target/var" \
        "${XUNLEI_PKG_DIR}/target/ui" 2>/dev/null || true
    fi
  else
    mkdir -p \
      "${KORAFS_HOME}/data" \
      "${KORAFS_HOME}/.config" \
      "${KORAFS_HOME}/.local/bin" \
      "${KORAFS_HOME}/.cache" \
      "${XUNLEI_PKG_DIR}/target/bin" \
      "${XUNLEI_PKG_DIR}/target/var" \
      "${XUNLEI_PKG_DIR}/target/ui" 2>/dev/null || true
  fi
fi

# 2.5 强制收紧核心配置、数据库与 TLS 私钥权限（无软链接跟随）
if [ "$(id -u)" -eq 0 ] && [ -x /usr/local/bin/korafs ] && [ -f "${KORAFS_CONFIG}" ] && [ ! -L "${KORAFS_CONFIG}" ]; then
  /usr/local/bin/korafs --config "${KORAFS_CONFIG}" --secure-runtime "${KORAFS_USER}" 2>/dev/null || true
else
  for db_f in "${KORAFS_CONFIG}" "${KORAFS_HOME}/data/korafs.db" "${KORAFS_HOME}/data/korafs.db-wal" "${KORAFS_HOME}/data/korafs.db-shm" "${KORAFS_HOME}/data/tls/key.pem"; do
    if [ -f "${db_f}" ] && [ ! -L "${db_f}" ]; then
      chmod 0600 "${db_f}" 2>/dev/null || true
      if [ "${db_f}" = "${KORAFS_CONFIG}" ] && id "${KORAFS_USER}" >/dev/null 2>&1; then
        chown -h "${KORAFS_USER}:${KORAFS_USER}" "${db_f}" 2>/dev/null || true
      fi
    fi
  done
fi
