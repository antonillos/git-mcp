#!/usr/bin/env bash
set -euo pipefail

script_dir="$(CDPATH= cd -- "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
prefix="${PREFIX:-$HOME/.local}"
bin_dir="${BIN_DIR:-${prefix}/libexec/git-mcp}"
share_dir="${SHARE_DIR:-${prefix}/share/git-mcp}"
launcher_dir="${prefix}/bin"
target_dir="${script_dir}/target"
binary="git-mcp"
case "${OSTYPE:-}" in
  msys*|cygwin*) binary="${binary}.exe" ;;
esac
build=true
force=false
roots=()
write_args=()

while (( $# )); do
  case "$1" in
    --allow-write)
      if [[ ${2:-} == /* ]]; then
        write_args+=("--allow-write=$2")
        shift
      else
        write_args+=(--allow-write)
      fi ;;
    --root)
      [[ $# -ge 2 && -d "$2" && "$2" == /* ]] || { printf 'Expected an absolute root directory\n' >&2; exit 2; }
      roots+=("$2")
      shift ;;
    --force) force=true ;;
    --no-build) build=false ;;
    -h|--help)
      printf 'Register git-mcp in Codex and OpenCode and install their shared skill. Repeat --root /absolute/path to add roots. Default: this checkout.\n'
      printf 'Usage: ./install.sh [--no-build] [--force] [--allow-write [DIRECTORY]]\nAllow exact roots or a subtree at or below a root.\nBuild and install the current checkout. --no-build reuses target/release.\n--force backs up and replaces a differing active skill.\nOverrides: PREFIX, BIN_DIR, SHARE_DIR, SKILLS_DIR. Default PREFIX: ~/.local.\nA command link is installed under PREFIX/bin when the path is available.\n'
      exit 0 ;;
    *) printf 'Error: unknown install option: %s\n' "$1" >&2; exit 2 ;;
  esac
  shift
done

source_skill="${script_dir}/skills/git-mcp/SKILL.md"
skill_dir="${SKILLS_DIR:-$HOME/.agents/skills}/git-mcp"
active_skill="${skill_dir}/SKILL.md"
bundled_skill_dir="${share_dir}/skills/git-mcp"

if [[ -L "${skill_dir}" || -L "${active_skill}" || ( -e "${active_skill}" && ! -f "${active_skill}" ) ]]; then
  printf 'Refusing to replace an unsafe skill path: %s\n' "${active_skill}" >&2
  exit 1
fi

if [[ -f "${active_skill}" ]] && ! cmp -s -- "${source_skill}" "${active_skill}"; then
  if [[ "${force}" != true ]]; then
    printf 'Skill differs at %s. Use --force to back up and replace it.\n' "${active_skill}" >&2
    exit 1
  fi
  backup="$(mktemp "${active_skill}.bak.XXXXXX")"
  cp -- "${active_skill}" "${backup}"
  printf 'Backed up skill: %s\n' "${backup}"
fi

source_binary="${target_dir}/release/${binary}"
if [[ "${build}" == true ]]; then
  printf 'Building current git-mcp sources...\n'
  (cd -- "${script_dir}" && cargo build --locked --release --target-dir "${target_dir}")
else
  printf 'Reusing %s without checking source freshness.\n' "${source_binary}" >&2
fi
if [[ ! -x "${source_binary}" ]]; then
  printf 'Error: expected a native release binary at %s\n' "${source_binary}" >&2
  exit 1
fi

mkdir -p -- "${bin_dir}" "${skill_dir}" "${bundled_skill_dir}"
pending="$(mktemp "${bin_dir}/.${binary}.XXXXXX")"
pending_skill=''
trap 'rm -f -- "${pending}"; if [[ -n "${pending_skill}" ]]; then rm -f -- "${pending_skill}"; fi' EXIT
install -m 755 -- "${source_binary}" "${pending}"
"${pending}" --help >/dev/null
if ! cmp -s -- "${source_skill}" "${bundled_skill_dir}/SKILL.md"; then
  install -m 644 -- "${source_skill}" "${bundled_skill_dir}/SKILL.md"
fi
if ! cmp -s -- "${source_skill}" "${active_skill}"; then
  pending_skill="$(mktemp "${skill_dir}/.SKILL.md.XXXXXX")"
  install -m 644 -- "${source_skill}" "${pending_skill}"
  mv -f -- "${pending_skill}" "${active_skill}"
fi
mv -f -- "${pending}" "${bin_dir}/${binary}"
printf 'Installed binary: %s\nInstalled skill: %s\n' "${bin_dir}/${binary}" "${skill_dir}/SKILL.md"

binary_path="$(CDPATH= cd -- "${bin_dir}" && pwd -P)/${binary}"
if (( ${#roots[@]} == 0 )); then roots=("$script_dir"); fi
root_args=()
for root in "${roots[@]}"; do root_args+=(--root "$root"); done
"$binary_path" register "$binary_path" ${write_args[@]+"${write_args[@]}"} "${root_args[@]}"
printf 'Registered git-mcp. Reload Codex and OpenCode.\n'
mkdir -p -- "${launcher_dir}"
launcher_path="${launcher_dir}/${binary}"
if [[ ! "${launcher_path}" -ef "${binary_path}" ]]; then
  if [[ -e "${launcher_path}" || -L "${launcher_path}" ]]; then
    printf 'Leaving existing command at %s. Use %s directly.\n' "${launcher_path}" "${binary_path}" >&2
  elif ! ln -s -- "${binary_path}" "${launcher_path}"; then
    printf 'Could not install command link. Use %s directly.\n' "${binary_path}" >&2
  fi
fi

if [[ "${launcher_path}" -ef "${binary_path}" ]]; then
  printf 'Command available at: %s\n' "${launcher_path}"
  resolved_command="$(command -v "${binary}" || true)"
  if [[ ! "${resolved_command}" -ef "${binary_path}" ]]; then
    printf 'To use %s in this shell, run:\n  export PATH=%q:"$PATH"\n' "${binary}" "${launcher_dir}"
  fi
fi
