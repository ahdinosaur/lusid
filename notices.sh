#!/bin/sh
# Write the notices each of lusid's two binaries carries: what the binary
# is built from, under which licenses, and the license files those
# packages ship. `lusid notices` and `lusid-apply --notices` print them.
#
#   sh notices.sh            write lusid/notices.txt and lusid-apply/notices.txt
#   sh notices.sh --check    write neither, and exit 1 where either is not
#                            what this would write
#
# The files are read from cargo's copy of each package, so a package cargo
# has not fetched is fetched first. Needs `cargo`, `git` and `jq`, and the
# toolchain `rust-toolchain.toml` names, whose own notices are the last
# file.
#
# No file is recognized and no license is picked: a package's license
# files are found by their names and copied byte for byte, each choice a
# package offers among them. A tool that matches a file's text against
# the licenses it knows gave a blank form in place of a file it did not
# know, with the copyright line the license asks for gone.
#
# A source file often holds a copyright line of its own, which no license
# file gives. Each such line of a package's files is printed too, found
# by the word and the year or the mark that follows it.
#
# So a notice under a name that says nothing of it is not found, nor the
# words of one in a source file. `notices/` holds those a person found,
# each in a directory named for its package and version:
# `notices/README.md` says how. A package that ships no file by such a
# name is refused by name until `notices/` holds its license.
set -eu

case "${1-}" in
  "") check="" ;;
  --check) check=1 ;;
  *)
    echo "usage: $0 [--check]" >&2
    exit 2
    ;;
esac

cd "$(dirname "$0")"

# One order of names and of lines on every machine.
export LC_ALL=C

binaries="lusid lusid-apply"

# Each target lusid is built for. What a binary links is what it links on
# any of them: a `lusid` for Linux holds the worker of each arch, so its
# notices are those of both.
targets="
  x86_64-unknown-linux-gnu
  aarch64-unknown-linux-gnu
  x86_64-apple-darwin
  aarch64-apple-darwin
  x86_64-pc-windows-msvc
  aarch64-pc-windows-msvc
"

# Between the fields of a line: a character no field holds, and no
# white space, so that an empty field stays one.
sep=$(printf '\037')
rule="------------------------------------------------------------------------"

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

# The files of a directory that say a license, a notice, who holds the
# copyright or what was taken from others: by their names, or by a
# directory of licenses they lie in.
license_files() {
  find "$@" -type f \( \
    -iname 'licen[cs]e*' -o -iname 'copying*' -o -iname 'copyright*' \
    -o -iname 'notice*' -o -iname 'unlicense*' -o -iname 'patents*' \
    -o -iname 'authors*' -o -iname 'acknowledg*' \
    -o -iname 'third_party*' -o -iname 'third-party*' \
    -o -ipath '*/licenses/*' -o -ipath '*/.licenses/*' \
    \) | sort
}

# A line of copyright, from the word to the line's end: the word, then a
# year or the mark of one.
copyright='(Portions )?Copyright( \([cC]\)| ©)? ?[0-9]{4}.*|Copyright (\([cC]\)|©).*'

cargo metadata --locked --format-version 1 > "$scratch/metadata.json"

# Every package of the lock: where it sorts, its name, its version, its
# license, its address, its directory, where it is from and the root of
# what it is from. lusid's own sort first, so that lusid's license is the
# first file.
jq -r '
  .workspace_root as $root
  | .packages[]
  | (.manifest_path | sub("/Cargo.toml$"; "")) as $dir
  | (if .source == null then ["0", "own", $root]
     elif (.source | startswith("git+")) then
       ["1", "git", ($dir | capture("^(?<root>.*/git/checkouts/[^/]+/[^/]+)").root)]
     else ["1", "registry", ""] end) as [$order, $from, $above]
  | [$order, .name, .version, (.license // "no license declared"),
     (.repository // ""), $dir, $from, $above]
  | join("\u001f")
' "$scratch/metadata.json" > "$scratch/packages"

source=$(jq -r '.packages[] | select(.name == "lusid") | .repository // ""' "$scratch/metadata.json")
if [ -z "$source" ]; then
  echo "$0: lusid's manifest names no \`repository\`, so the notices would name no source" >&2
  exit 1
fi

# Every binary links Rust's standard library, whose notices its toolchain
# holds as one page.
rust=$(rustc --version)
rust_notices="$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html"
if [ ! -f "$rust_notices" ]; then
  echo "$0: $rust holds no notices of its standard library at $rust_notices" >&2
  exit 1
fi

failed=""
: > "$scratch/kept"
for binary in $binaries; do
  # What the binary is made from: the packages it links, and the macro
  # packages that write code for them. No package of its tests, and none
  # that only a build script uses. A line of the tree is `<name>
  # v<version>`, then an address and a mark where either applies.
  : > "$scratch/tree"
  for target in $targets; do
    cargo tree --locked -p "$binary" -e normal --target "$target" --prefix none --format '{p}' >> "$scratch/tree"
  done
  sed -E "s/^([^ ]+) v([^ ]+).*$/\1${sep}\2/" "$scratch/tree" | sort -u > "$scratch/linked"
  awk -F "$sep" 'NR == FNR { linked[$1 FS $2] = 1; next } ($2 FS $3) in linked' \
    "$scratch/linked" "$scratch/packages" | sort > "$scratch/of-binary"
  if [ "$(wc -l < "$scratch/linked")" -ne "$(wc -l < "$scratch/of-binary")" ]; then
    echo "$0: $binary takes a package that \`cargo metadata\` does not name, or names twice" >&2
    exit 1
  fi

  # Each license file of each package: the package, what the file is
  # called in the notices, and the file.
  : > "$scratch/files"
  : > "$scratch/copyrights"
  while IFS="$sep" read -r _ name version _ _ dir from above; do
    case "$from" in
      # lusid's own packages hold no license file: lusid's is at its root.
      own) found="$above/LICENSE" base="$above" ;;
      *) found=$(license_files "$dir") base="$dir" ;;
    esac
    # A package of a repository's may leave its license at that root.
    if [ -z "$found" ] && [ "$from" = git ]; then
      found=$(license_files "$above" -maxdepth 1) base="$above"
    fi
    if [ -n "$found" ]; then
      printf '%s\n' "$found" | while read -r file; do
        printf '%s\037%s\037%s\037%s\n' "$name" "$version" "${file#"$base"/}" "$file" >> "$scratch/files"
      done
    fi
    # The copyright lines of the package's files, each once. A comment's
    # close after one is no part of it.
    if [ "$from" != own ]; then
      grep -rhoIE "$copyright" "$dir" | sed -E 's/[[:space:]]*(\*\/)?[[:space:]]*$//' | sort -u > "$scratch/lines"
      if [ -s "$scratch/lines" ]; then
        {
          printf '\n%s %s:\n' "$name" "$version"
          sed 's/^/  /' "$scratch/lines"
        } >> "$scratch/copyrights"
      fi
    fi
    # What lusid keeps for a package that ships too little: of this
    # version, so that a package that moves is read again.
    kept=""
    if [ -d "notices/$name-$version" ]; then
      echo "$name-$version" >> "$scratch/kept"
      kept=$(find "notices/$name-$version" -type f | sort)
    fi
    if [ -n "$kept" ]; then
      printf '%s\n' "$kept" | while read -r file; do
        printf '%s\037%s\037%s\037%s\n' "$name" "$version" "$file" "$file" >> "$scratch/files"
      done
    elif [ -z "$found" ]; then
      echo "$0: $name $version, which $binary takes, ships no license file, and notices/$name-$version holds none" >&2
      failed=1
    fi
  done < "$scratch/of-binary"

  # A file's hash goes before its line, so that a file several packages
  # ship alike is given once.
  cut -d "$sep" -f 4 "$scratch/files" | git hash-object --no-filters --stdin-paths > "$scratch/hashes"
  paste -d "$sep" "$scratch/hashes" "$scratch/files" > "$scratch/hashed"

  {
    printf '%s, what it is built from, and the licenses\n\n' "$binary"
    printf 'The source of lusid is at %s\n' "$source"
    printf 'lusid is under the EUPL-1.2, whose text is the first license file below.\n\n'

    printf '== Packages ==\n\n'
    printf 'Each package a build of %s for Linux, macOS or Windows is made from,\n' "$binary"
    printf 'with the license its manifest declares: those it links, and the macro\n'
    printf 'packages that write code for them. Where a package offers a choice, lusid\n'
    printf 'takes it under a license that the %s in its source allows.\n\n' '`deny.toml`'
    awk -F "$sep" '{ printf "%s %s (%s)%s\n", $2, $3, $4, ($5 == "" ? "" : " " $5) }' "$scratch/of-binary"

    printf '\n== Copyright lines ==\n\n'
    printf 'Each line of copyright that a file of those packages holds, in its source\n'
    printf 'as in its license files, a package at a time.\n'
    cat "$scratch/copyrights"

    printf '\n== License files ==\n\n'
    printf 'Each file of the packages above whose name says a license, a notice or\n'
    printf 'its authors, byte for byte. A file that several packages ship alike is\n'
    printf 'given once, under each of their names. A file under %s is one that\n' '`notices/`'
    printf 'lusid keeps in its source, for a package whose own files say too little:\n'
    printf '%s there says where each is from.\n\n' '`notices/README.md`'
    printf 'Every build also links the standard library of Rust. Its notices are the\n'
    printf 'last file here: a web page, as its toolchain holds it.\n'
    cut -d "$sep" -f 1 "$scratch/hashed" | awk '!seen[$0]++' | while read -r hash; do
      printf '\n%s\n' "$rule"
      awk -F "$sep" -v hash="$hash" '$1 == hash { printf "%s %s: %s\n", $2, $3, $4 }' "$scratch/hashed"
      printf '%s\n\n' "$rule"
      cat "$(awk -F "$sep" -v hash="$hash" '$1 == hash { print $5; exit }' "$scratch/hashed")"
      printf '\n'
    done
    printf '\n%s\n' "$rule"
    printf 'The standard library of %s: share/doc/rust/COPYRIGHT-library.html\n' "$rust"
    printf '%s\n\n' "$rule"
    cat "$rust_notices"
  } > "$scratch/$binary.txt"
done

# A directory kept for a package, or for a version of one, that neither
# binary takes any more.
for kept in notices/*/; do
  kept=${kept#notices/}
  kept=${kept%/}
  if ! grep -q -x -F "$kept" "$scratch/kept"; then
    echo "$0: notices/$kept is of no package and version that a binary takes: read the package as it is now, then move or remove the directory and its line of notices/README.md" >&2
    failed=1
  fi
done
[ -z "$failed" ] || exit 1

for binary in $binaries; do
  if [ -z "$check" ]; then
    cp "$scratch/$binary.txt" "$binary/notices.txt"
  elif ! cmp -s "$scratch/$binary.txt" "$binary/notices.txt"; then
    echo "$0: $binary/notices.txt is not what this writes now: run \`just notices\`, and commit what it writes" >&2
    failed=1
  fi
done
[ -z "$failed" ]
