#!/usr/bin/env bash
set -euo pipefail

# KoraFS 一键安装 / 升级脚本（Linux amd64）
# 默认部署：
#   curl -fsSL https://raw.githubusercontent.com/88860/korafs/main/deploy/install.sh | sudo bash
#
# 可选环境变量：
#   KORAFS_DATA_DIR=/data       网盘存储根目录（默认 /data）
#   KORAFS_PORT=8090            Web HTTP 监听端口（默认 8090）
#   KORAFS_PUBLIC=1             1=公开监听所有网卡（默认），0=仅监听 127.0.0.1（反代模式）
#   KORAFS_ADMIN=admin          初始管理员用户名（默认 admin）
#   KORAFS_PASS=...             初始管理员密码（留空则自动生成随机密码并打印）
#   KORAFS_VERSION=latest       安装指定版本（如 v1.0.0，默认 latest）
#
# 原生 HTTPS 部署环境变量（可选，配置后部署时即自动启用 rustls HTTPS）：
#   KORAFS_TLS_CERT=/path/cert.pem   PEM 证书链文件路径（如 Let's Encrypt fullchain.pem / CF 源证书）
#   KORAFS_TLS_KEY=/path/key.pem     PEM 私钥文件路径（自动以 0600 权限导入数据目录）
#   KORAFS_HTTPS_PORT=8443           原生 HTTPS 监听端口（支持 443，默认 8443）
#   KORAFS_TLS_REDIRECT=0            1=自动将 HTTP 重定向至 HTTPS，0=双栈共存（默认 0）

REPO="88860/korafs"
KORAFS_HOME="${KORAFS_HOME:-/opt/korafs}"
KORAFS_USER="${KORAFS_USER:-korafs}"
KORAFS_DATA_DIR="${KORAFS_DATA_DIR:-/data}"
KORAFS_PORT="${KORAFS_PORT:-8090}"
KORAFS_PUBLIC="${KORAFS_PUBLIC:-1}"
KORAFS_ADMIN="${KORAFS_ADMIN:-admin}"
KORAFS_PASS="${KORAFS_PASS:-}"
KORAFS_VERSION="${KORAFS_VERSION:-latest}"
KORAFS_TLS_CERT="${KORAFS_TLS_CERT:-}"
KORAFS_TLS_KEY="${KORAFS_TLS_KEY:-}"
KORAFS_HTTPS_PORT="${KORAFS_HTTPS_PORT:-8443}"
KORAFS_TLS_REDIRECT="${KORAFS_TLS_REDIRECT:-0}"

info()  { printf '\033[1;34m[KoraFS]\033[0m %s\n' "$*"; }
ok()    { printf '\033[1;32m[KoraFS]\033[0m %s\n' "$*"; }
warn()  { printf '\033[1;33m[KoraFS]\033[0m %s\n' "$*"; }
fatal() { printf '\033[1;31m[KoraFS]\033[0m %s\n' "$*" >&2; exit 1; }

if [ "$(id -u)" -ne 0 ]; then
  fatal "请使用 root 权限运行，例如：curl -fsSL https://raw.githubusercontent.com/${REPO}/main/deploy/install.sh | sudo bash"
fi

ARCH="$(uname -m)"
case "${ARCH}" in
  x86_64|amd64) ASSET="korafs-linux-amd64.tar.gz" ;;
  *) fatal "当前架构 (${ARCH}) 暂未提供预编译包，目前支持 Linux x86_64 (amd64)。" ;;
esac

for cmd in curl tar systemctl; do
  command -v "${cmd}" >/dev/null 2>&1 || fatal "缺少必要系统命令：${cmd}"
done

if ! printf '%s' "${KORAFS_PORT}" | grep -Eq '^[0-9]+$' || [ "${KORAFS_PORT}" -lt 1 ] || [ "${KORAFS_PORT}" -gt 65535 ]; then
  fatal "KORAFS_PORT 必须是 1-65535 的整数。"
fi
if ! printf '%s' "${KORAFS_HTTPS_PORT}" | grep -Eq '^[0-9]+$' || [ "${KORAFS_HTTPS_PORT}" -lt 1 ] || [ "${KORAFS_HTTPS_PORT}" -gt 65535 ]; then
  fatal "KORAFS_HTTPS_PORT 必须是 1-65535 的整数。"
fi
if ! printf '%s' "${KORAFS_USER}" | grep -Eq '^[a-z_][a-z0-9_-]*$'; then
  fatal "KORAFS_USER 用户名格式无效：${KORAFS_USER}"
fi
case "${KORAFS_HOME}" in
  /*)
    if printf '%s' "${KORAFS_HOME}" | grep -Eq '[|&\\[:space:]]'; then
      fatal "KORAFS_HOME 不得包含特殊字符或空白：${KORAFS_HOME}"
    fi
    ;;
  *) fatal "KORAFS_HOME 必须是绝对路径：${KORAFS_HOME}" ;;
esac

if [ -n "${KORAFS_TLS_CERT}" ] || [ -n "${KORAFS_TLS_KEY}" ]; then
  [ -n "${KORAFS_TLS_CERT}" ] && [ -n "${KORAFS_TLS_KEY}" ] || fatal "启用原生 HTTPS 时必须同时指定 KORAFS_TLS_CERT 与 KORAFS_TLS_KEY。"
  [ -r "${KORAFS_TLS_CERT}" ] || fatal "无法读取证书文件：${KORAFS_TLS_CERT}"
  [ -r "${KORAFS_TLS_KEY}" ] || fatal "无法读取私钥文件：${KORAFS_TLS_KEY}"
fi

if [ "${KORAFS_VERSION}" = "latest" ]; then
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
  case "${KORAFS_VERSION}" in
    v*) ;;
    *) KORAFS_VERSION="v${KORAFS_VERSION}" ;;
  esac
  BASE_URL="https://github.com/${REPO}/releases/download/${KORAFS_VERSION}"
fi

TMP_DIR="$(mktemp -d)"
cleanup() { rm -rf "${TMP_DIR}"; }
trap cleanup EXIT

info "正在下载 KoraFS (${KORAFS_VERSION} / ${ASSET})..."
curl -fL --retry 3 --connect-timeout 15 "${BASE_URL}/${ASSET}" -o "${TMP_DIR}/${ASSET}" \
  || fatal "下载失败，请检查网络连接或 GitHub Releases 访问。"

curl -fsSL --connect-timeout 10 "${BASE_URL}/${ASSET}.sha256" -o "${TMP_DIR}/${ASSET}.sha256" \
  || fatal "下载 SHA256 校验文件失败，已中止安装！"
(cd "${TMP_DIR}" && sha256sum -c "${ASSET}.sha256") || fatal "安装包 SHA256 校验失败！"
ok "SHA256 完整性校验通过。"

# 1. 创建专用低权限系统账号
if ! id "${KORAFS_USER}" >/dev/null 2>&1; then
  info "创建系统账号 ${KORAFS_USER}..."
  useradd --system --home-dir "${KORAFS_HOME}" --shell /usr/sbin/nologin "${KORAFS_USER}"
fi

# 运行主目录与主程序归运行账号所有以支持原子配置写入与在线更新；特权执行副本与脚本归 root 所有
install -d -m 0755 -o "${KORAFS_USER}" -g "${KORAFS_USER}" "${KORAFS_HOME}" "${KORAFS_HOME}/data" "${KORAFS_HOME}/.config" "${KORAFS_HOME}/.local" "${KORAFS_HOME}/.cache"

# 2. 若服务正在运行则先停止，保证二进制平滑替换
IS_UPGRADE=0
if [ -f "${KORAFS_HOME}/config.yaml" ]; then
  IS_UPGRADE=1
  info "检测到已有配置，将执行保留数据与配置的平滑升级..."
fi
if systemctl is-active --quiet korafs 2>/dev/null; then
  systemctl stop korafs
fi

# 3. 解压主程序与部署脚本（不覆盖已有 config.yaml 与 data/）
tar -xzf "${TMP_DIR}/${ASSET}" -C "${TMP_DIR}"
install -m 0755 -o "${KORAFS_USER}" -g "${KORAFS_USER}" "${TMP_DIR}/korafs" "${KORAFS_HOME}/korafs"
# 存储属主守护与运行时权限收紧子命令以 root 运行，使用 root 属主副本
install -m 0755 -o root -g root "${TMP_DIR}/korafs" /usr/local/bin/korafs
install -d -m 0755 -o root -g root "${KORAFS_HOME}/deploy" /usr/local/libexec/korafs
for f in korafs-prepare.sh korafs.service korafs-owner.service nginx.conf Caddyfile; do
  if [ -f "${TMP_DIR}/deploy/${f}" ]; then
    install -m 0644 -o root -g root "${TMP_DIR}/deploy/${f}" "${KORAFS_HOME}/deploy/${f}"
  fi
done
if [ -f "${TMP_DIR}/deploy/korafs-prepare.sh" ]; then
  install -m 0755 -o root -g root "${TMP_DIR}/deploy/korafs-prepare.sh" /usr/local/libexec/korafs/korafs-prepare.sh
fi
chmod 0755 "${KORAFS_HOME}/deploy/korafs-prepare.sh"
if [ -f "${TMP_DIR}/config.example.yaml" ]; then
  install -m 0644 -o root -g root "${TMP_DIR}/config.example.yaml" "${KORAFS_HOME}/config.example.yaml"
fi

# 4. 准备运行目录与基础多媒体/压缩包依赖（ffmpeg/ffprobe + 7z）
info "正在准备运行环境与基础依赖（ffmpeg / 7z）..."
KORAFS_USER="${KORAFS_USER}" KORAFS_HOME="${KORAFS_HOME}" KORAFS_CONFIG="${KORAFS_HOME}/config.yaml" /usr/local/libexec/korafs/korafs-prepare.sh

# 5. 首次安装：初始化配置、数据目录与管理员账号
INIT_OUTPUT=""
if [ "${IS_UPGRADE}" -eq 0 ]; then
  mkdir -p "${KORAFS_DATA_DIR}"
  chown "${KORAFS_USER}:${KORAFS_USER}" "${KORAFS_DATA_DIR}" 2>/dev/null || true

  INIT_ARGS=(--config "${KORAFS_HOME}/config.yaml" -d "${KORAFS_DATA_DIR}" -p "${KORAFS_PORT}" --init-admin "${KORAFS_ADMIN}")
  if [ "${KORAFS_PUBLIC}" = "1" ]; then
    INIT_ARGS+=(--public)
  fi

  info "正在初始化配置与管理员账号..."
  if [ -n "${KORAFS_PASS}" ]; then
    INIT_OUTPUT="$(cd "${KORAFS_HOME}" && su -s /bin/sh "${KORAFS_USER}" -c 'HOME="$1"; KORAFS_ADMIN_PASSWORD="$2"; export HOME KORAFS_ADMIN_PASSWORD; shift 2; exec "$@"' _ "${KORAFS_HOME}" "${KORAFS_PASS}" "${KORAFS_HOME}/korafs" "${INIT_ARGS[@]}" 2>&1)"
  else
    INIT_OUTPUT="$(cd "${KORAFS_HOME}" && su -s /bin/sh "${KORAFS_USER}" -c 'HOME="$1"; export HOME; shift; exec "$@"' _ "${KORAFS_HOME}" "${KORAFS_HOME}/korafs" "${INIT_ARGS[@]}" 2>&1)"
  fi
fi

# 5.5 若传入部署期 TLS 证书，自动导入并写入 config.yaml 的 server.tls 配置
TLS_CONFIGURED=0
if [ -n "${KORAFS_TLS_CERT}" ] && [ -n "${KORAFS_TLS_KEY}" ]; then
  info "正在导入部署期 HTTPS 证书并写入 server.tls 配置..."
  install -d -m 0700 -o "${KORAFS_USER}" -g "${KORAFS_USER}" "${KORAFS_HOME}/data/tls"
  install -m 0644 -o "${KORAFS_USER}" -g "${KORAFS_USER}" "${KORAFS_TLS_CERT}" "${KORAFS_HOME}/data/tls/cert.pem"
  install -m 0600 -o "${KORAFS_USER}" -g "${KORAFS_USER}" "${KORAFS_TLS_KEY}" "${KORAFS_HOME}/data/tls/key.pem"

  TLS_REDIRECT_BOOL="false"
  if [ "${KORAFS_TLS_REDIRECT}" = "1" ] || [ "${KORAFS_TLS_REDIRECT}" = "true" ]; then
    TLS_REDIRECT_BOOL="true"
  fi

  awk -v port="${KORAFS_HTTPS_PORT}" -v redir="${TLS_REDIRECT_BOOL}" '
    function print_tls() {
      print "  tls:"
      print "    enabled: true"
      print "    cert_path: \"./data/tls/cert.pem\""
      print "    key_path: \"./data/tls/key.pem\""
      print "    https_port: " port
      print "    redirect_http: " redir
    }
    BEGIN { in_server = 0; in_tls = 0; written = 0 }
    /^server:[[:space:]]*$/ { in_server = 1; print; next }
    /^[^[:space:]#]/ {
      if (in_server && !written) { print_tls(); written = 1 }
      in_server = 0
      in_tls = 0
      print
      next
    }
    in_server && /^  tls:[[:space:]]*$/ {
      in_tls = 1
      if (!written) { print_tls(); written = 1 }
      next
    }
    in_tls {
      if (/^    / || /^[[:space:]]*$/) { next }
      in_tls = 0
    }
    { print }
    END {
      if (in_server && !written) { print_tls() }
    }
  ' "${KORAFS_HOME}/config.yaml" > "${TMP_DIR}/config.yaml.new"
  install -m 0600 -o "${KORAFS_USER}" -g "${KORAFS_USER}" "${TMP_DIR}/config.yaml.new" "${KORAFS_HOME}/config.yaml"
  TLS_CONFIGURED=1
  ok "原生 HTTPS 证书已就绪（端口 ${KORAFS_HTTPS_PORT}，HTTP 跳转: ${TLS_REDIRECT_BOOL}）。"
fi

# 6. 安装并启动 systemd 主服务与存储属主守护
for unit in korafs.service korafs-owner.service; do
  install -m 0644 "${KORAFS_HOME}/deploy/${unit}" "/etc/systemd/system/${unit}"
  if [ "${KORAFS_HOME}" != "/opt/korafs" ] || [ "${KORAFS_USER}" != "korafs" ]; then
    sed -i \
      -e "s|User=korafs|User=${KORAFS_USER}|g" \
      -e "s|Group=korafs|Group=${KORAFS_USER}|g" \
      -e "s|Environment=KORAFS_USER=korafs|Environment=KORAFS_USER=${KORAFS_USER}|g" \
      -e "s|--own-storage korafs|--own-storage ${KORAFS_USER}|g" \
      -e "s|/opt/korafs|${KORAFS_HOME}|g" \
      "/etc/systemd/system/${unit}"
  fi
done
systemctl daemon-reload
systemctl enable --now korafs korafs-owner
systemctl restart korafs-owner

# 7. 等待健康检查就绪
CHECK_PORT="${KORAFS_PORT}"
if [ "${IS_UPGRADE}" -eq 1 ] && [ -f "${KORAFS_HOME}/config.yaml" ]; then
  CFG_PORT="$(awk '/^server:[[:space:]]*$/{s=1;next} /^[^[:space:]#]/{s=0} s && /^[[:space:]]+listen:/{gsub(/["'\'']/, "", $2); n=split($2,a,":"); if (a[n] ~ /^[0-9]+$/) print a[n]; exit}' "${KORAFS_HOME}/config.yaml" || true)"
  if [ -n "${CFG_PORT}" ]; then
    CHECK_PORT="${CFG_PORT}"
  fi
fi
READY=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if curl -fsS "http://127.0.0.1:${CHECK_PORT}/api/v1/public/ui" >/dev/null 2>&1; then
    READY=1
    break
  fi
  sleep 1
done

SERVER_IP="$(hostname -I 2>/dev/null | awk '{print $1}')"
[ -n "${SERVER_IP}" ] || SERVER_IP="127.0.0.1"

echo ""
if [ "${READY}" -eq 1 ]; then
  ok "KoraFS 部署成功并已启动！"
else
  warn "KoraFS 服务已启动，请通过 systemctl status korafs 查看运行状态。"
fi
echo "------------------------------------------------------------"
if [ "${KORAFS_PUBLIC}" = "1" ]; then
  echo "  HTTP 地址 : http://${SERVER_IP}:${CHECK_PORT}"
else
  echo "  本地监听 : http://127.0.0.1:${CHECK_PORT}（请配合 Nginx/Caddy 反向代理）"
fi
if [ "${TLS_CONFIGURED}" -eq 1 ]; then
  echo "  HTTPS地址 : https://${SERVER_IP}:${KORAFS_HTTPS_PORT}"
fi
echo "  安装目录 : ${KORAFS_HOME}"
echo "  配置文件 : ${KORAFS_HOME}/config.yaml"
if [ "${IS_UPGRADE}" -eq 0 ]; then
  echo "  存储目录 : ${KORAFS_DATA_DIR}"
  echo "  初始化信息:"
  printf '%s\n' "${INIT_OUTPUT}" | sed 's/^/    /'
fi
echo "  HTTPS部署: 方式1(自动证书反代) 推荐参考 ${KORAFS_HOME}/deploy/Caddyfile 或 nginx.conf"
echo "             方式2(原生 rustls)  传入 KORAFS_TLS_CERT/KEY/HTTPS_PORT 重跑脚本或编辑 config.yaml server.tls"
echo "             方式3(Cloudflare)   支持 Full Strict（导入 CF 15 年源证书）或 Cloudflare Tunnel"
echo "  服务管理 : systemctl status|restart|stop korafs"
echo "  运行日志 : journalctl -u korafs -f"
echo "  彻底卸载 : sudo /usr/local/bin/korafs --config ${KORAFS_HOME}/config.yaml --uninstall-all --yes"
echo "------------------------------------------------------------"
