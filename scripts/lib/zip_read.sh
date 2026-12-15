# Zip readers for the archive verifiers. Source this file; do not execute it.
# Git Bash on GitHub's Windows runners may not ship unzip, so fall back to
# python3 or bsdtar, matching the fallbacks used when the archives are created.

# zip_list <archive>: print one entry name per line.
zip_list() {
  if command -v unzip >/dev/null 2>&1; then
    unzip -Z1 "$1"
  elif command -v python3 >/dev/null 2>&1; then
    # Write bytes: text mode on Windows would append CR to every name.
    python3 -c 'import sys, zipfile
for name in zipfile.ZipFile(sys.argv[1]).namelist():
    sys.stdout.buffer.write((name + "\n").encode())' "$1"
  elif command -v bsdtar >/dev/null 2>&1; then
    bsdtar -tf "$1"
  else
    echo "missing zip reader: install unzip, python3, or bsdtar" >&2
    return 1
  fi
}

# zip_cat <archive> <entry>: print the contents of one entry.
zip_cat() {
  if command -v unzip >/dev/null 2>&1; then
    unzip -p "$1" "$2"
  elif command -v python3 >/dev/null 2>&1; then
    python3 -c 'import sys, zipfile
sys.stdout.buffer.write(zipfile.ZipFile(sys.argv[1]).read(sys.argv[2]))' "$1" "$2"
  elif command -v bsdtar >/dev/null 2>&1; then
    bsdtar -xOf "$1" "$2"
  else
    echo "missing zip reader: install unzip, python3, or bsdtar" >&2
    return 1
  fi
}
