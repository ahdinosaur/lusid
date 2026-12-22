#!/bin/sh
# Write `this-mac.toml` beside this script: the entries of `lusid.toml`,
# with this Mac's hostname, arch, macOS version and user in the place of
# the example's. lusid holds an entry with no `remote` to the machine it
# runs on, and none of the four is known before the Mac is.
#
# It reads the Mac with `hostname`, `uname`, `sw_vers` and `id`, and
# writes that one file.
set -eu

here=$(dirname "$0")

if [ "$(uname -s)" != "Darwin" ]; then
  echo "$0: this machine is $(uname -s), and the example's entries declare a Mac: run it on the Mac the example is applied to" >&2
  exit 1
fi

machine=$(uname -m)
case "$machine" in
  arm64) arch="aarch64" ;;
  x86_64) arch="x86-64" ;;
  *)
    echo "$0: \`uname -m\` says $machine, which is no arch lusid names" >&2
    exit 1
    ;;
esac

version=$(sw_vers -productVersion)
major=${version%%.*}

host=$(hostname)
user=$(id -un)
group=$(id -gn)

# Each value goes into a TOML string by a `sed` replacement, as it is.
for value in "$host" "$user" "$HOME" "$group"; do
  case "$value" in
    "" | *[\"\\\&\|]*)
      echo "$0: \"$value\" is empty, or holds a quote, a backslash, an ampersand or a bar, which this script cannot write into an entry: write examples/macos/this-mac.toml by hand, from lusid.toml" >&2
      exit 1
      ;;
  esac
done

sed \
  -e "s|^hostname = .*|hostname = \"$host\"|" \
  -e "s|^arch = .*|arch = \"$arch\"|" \
  -e "s|^os = .*|os = { type = \"macos\", macos = $major }|" \
  -e "s|^user = .*|user = { name = \"$user\", home = \"$HOME\", primary_group = \"$group\" }|" \
  "$here/lusid.toml" > "$here/this-mac.toml"

echo "$0: wrote $here/this-mac.toml for $host, $arch, macOS $major, as $user" >&2
