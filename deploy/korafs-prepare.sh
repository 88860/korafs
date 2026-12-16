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
CHOWN_MARK_DIR="${KORAFS_HOME}/data/.chown_marks"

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

# 2. 创建数据目录与迅雷 DSM 兼容目录
mkdir -p \
  "${KORAFS_HOME}/data" \
  "${KORAFS_HOME}/.config" \
  "${KORAFS_HOME}/.local/bin" \
  "${CHOWN_MARK_DIR}" \
  "${SYNO_DIR}/synoman/webman/modules" \
  "${XUNLEI_PKG_DIR}/target/bin" \
  "${XUNLEI_PKG_DIR}/target/var" \
  "${XUNLEI_PKG_DIR}/target/ui" \
  "${KORAFS_SYS_PREFIX}/etc"

if [ ! -f "${SYNO_CONF}" ]; then
  cat <<'EOF' > "${SYNO_CONF}"
unique="synology_geminilake_920+"
model="DS920+"
upnpmodelname="KoraFS"
company_title="KoraFS"
EOF
fi

if id "${KORAFS_USER}" >/dev/null 2>&1; then
  chown -R "${KORAFS_USER}:${KORAFS_USER}" \
    "${KORAFS_HOME}/data" \
    "${KORAFS_HOME}/.config" \
    "${KORAFS_HOME}/.local" \
    "${SYNO_DIR}" \
    "${XUNLEI_PKG_DIR}" \
    "${SYNO_CONF}" 2>/dev/null || true
fi

# 3. 对配置挂载路径下的所有文件和子目录赋予所有权（首次部署递归赋权并写标记，后续重启秒级跳过）
if [ -f "${KORAFS_CONFIG}" ]; then
  while IFS= read -r raw_line || [ -n "${raw_line}" ]; do
    case "${raw_line}" in
      *path:*)
        trimmed="${raw_line#"${raw_line%%[![:space:]]*}"}"
        case "${trimmed}" in
          path:*)
            val="${trimmed#path:}"
            val="${val%%#*}"
            val="${val#"${val%%[![:space:]]*}"}"
            val="${val%"${val##*[![:space:]]}"}"
            val="${val#\"}"
            val="${val%\"}"
            val="${val#\'}"
            val="${val%\'}"
            case "${val}" in
              /*)
                if [ "${val}" != "/" ]; then
                  mkdir -p "${val}" 2>/dev/null || true
                  mark_key="$(printf '%s' "${val}" | cksum | awk '{print $1 "_" $2}')"
                  mark_file="${CHOWN_MARK_DIR}/${mark_key}.done"
                  if [ ! -f "${mark_file}" ]; then
                    if id "${KORAFS_USER}" >/dev/null 2>&1; then
                      chown -R "${KORAFS_USER}:${KORAFS_USER}" "${val}" 2>/dev/null || true
                      if command -v setfacl >/dev/null 2>&1; then
                        setfacl -R -m "u:${KORAFS_USER}:rwX,g:${KORAFS_USER}:rwX" "${val}" 2>/dev/null || true
                        setfacl -R -d -m "u:${KORAFS_USER}:rwx,g:${KORAFS_USER}:rwx" "${val}" 2>/dev/null || true
                      fi
                    fi
                    chmod -R u+rwX "${val}" 2>/dev/null || true
                    printf '%s\n' "${val}" > "${mark_file}" 2>/dev/null || true
                    if id "${KORAFS_USER}" >/dev/null 2>&1; then
                      chown "${KORAFS_USER}:${KORAFS_USER}" "${mark_file}" 2>/dev/null || true
                    fi
                  else
                    if id "${KORAFS_USER}" >/dev/null 2>&1; then
                      chown "${KORAFS_USER}:${KORAFS_USER}" "${val}" 2>/dev/null || true
                      if command -v setfacl >/dev/null 2>&1; then
                        setfacl -m "u:${KORAFS_USER}:rwX,g:${KORAFS_USER}:rwX" "${val}" 2>/dev/null || true
                        setfacl -d -m "u:${KORAFS_USER}:rwx,g:${KORAFS_USER}:rwx" "${val}" 2>/dev/null || true
                      fi
                    fi
                    chmod u+rwX "${val}" 2>/dev/null || true
                  fi
                fi
                ;;
            esac
            ;;
        esac
        ;;
    esac
  done < "${KORAFS_CONFIG}"
fi
