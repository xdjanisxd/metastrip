#!/usr/bin/env bash
set -euo pipefail

BIN_NAME="metastrip"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="${HOME}/.local/bin"
USE_SUDO=0
SKIP_BUILD=0
UNINSTALL=0

usage() {
    cat <<EOF
${BIN_NAME} Linux Kurulum Scripti

Kullanım:
  ./install.sh [SEÇENEKLER]

Seçenekler:
  --system          Sistem geneline kur (/usr/local/bin, sudo gerektirebilir)
  --prefix <DİZİN>  Özel kurulum dizini belirt (varsayılan: ~/.local/bin)
  --no-build        Derleme adımını atla (mevcut target/release/${BIN_NAME} kullanılır)
  --uninstall       Kurulu ${BIN_NAME} dosyasını hedef dizinden kaldır
  -h, --help        Bu yardım mesajını göster
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --system)
            INSTALL_DIR="/usr/local/bin"
            USE_SUDO=1
            shift
            ;;
        --prefix)
            if [[ $# -lt 2 ]]; then
                echo "Hata: --prefix için bir dizin belirtilmelidir." >&2
                exit 1
            fi
            INSTALL_DIR="$2"
            shift 2
            ;;
        --no-build)
            SKIP_BUILD=1
            shift
            ;;
        --uninstall)
            UNINSTALL=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Hata: Bilinmeyen seçenek: $1" >&2
            usage >&2
            exit 1
            ;;
    esac
done

run_priv() {
    if [[ "${USE_SUDO}" -eq 1 && "$(id -u)" -ne 0 ]]; then
        sudo "$@"
    else
        "$@"
    fi
}

TARGET_PATH="${INSTALL_DIR}/${BIN_NAME}"

if [[ "${UNINSTALL}" -eq 1 ]]; then
    if [[ -f "${TARGET_PATH}" ]]; then
        run_priv rm -f "${TARGET_PATH}"
        echo "Kaldırıldı: ${TARGET_PATH}"
    else
        echo "Kurulu dosya bulunamadı: ${TARGET_PATH}"
    fi
    exit 0
fi

if [[ "${SKIP_BUILD}" -eq 0 ]]; then
    if ! command -v cargo >/dev/null 2>&1; then
        echo "Hata: 'cargo' bulunamadı. Rust kurulumu için: https://rustup.rs" >&2
        exit 1
    fi
    echo "Release derlemesi yapılıyor..."
    (cd "${SCRIPT_DIR}" && cargo build --release)
fi

BIN_SOURCE="${SCRIPT_DIR}/target/release/${BIN_NAME}"
if [[ ! -f "${BIN_SOURCE}" ]]; then
    echo "Hata: Derlenmiş dosya bulunamadı: ${BIN_SOURCE}" >&2
    echo "Lütfen --no-build olmadan tekrar çalıştırın." >&2
    exit 1
fi

run_priv mkdir -p "${INSTALL_DIR}"
run_priv install -m 0755 "${BIN_SOURCE}" "${TARGET_PATH}"

echo "Kurulum tamamlandı: ${TARGET_PATH}"

case ":${PATH}:" in
    *":${INSTALL_DIR}:"*)
        echo "Doğrudan çalıştırabilirsin: ${BIN_NAME}"
        ;;
    *)
        echo ""
        echo "Uyarı: '${INSTALL_DIR}' şu an PATH içinde değil."
        echo "Eklemek için kabuk yapılandırmana (~/.bashrc veya ~/.zshrc) şu satırı ekleyebilirsin:"
        echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
        ;;
esac
