#!/bin/sh
# Install only Reader's parser and classifier, without a second TTS stack.
set -eu
root=${1:?Pass the path to the reader checkout}
test "$(git -C "$root" rev-parse HEAD)" = 44fe27d32356ca75d74453e48ae15d9e3aac6190
dest="$(dirname "$0")/reader"
mkdir -p "$dest"
touch "$dest/__init__.py"
for file in interfaces/text_parser.py parsers/epub_parser.py text_processing/content_classifier.py; do
    mkdir -p "$dest/${file%/*}"
    cp "$root/reader/$file" "$dest/$file"
done
cp "$root/LICENSE" "$dest/LICENSE"
