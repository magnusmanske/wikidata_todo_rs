#!/usr/bin/env bash
# Deploy and restart Toolforge services. Copies the old state files into the
# state directory once, on the first deploy after the move.
set -euo pipefail
ssh login.toolforge.org 'become wikidata-todo bash -lc "
  cd ~/wikidata_todo_rs/ &&
  git pull &&
  mkdir -p ~/wikidata_todo_rs_state &&
  { [ ! -f ~/beacon_targets.json ] || [ -e ~/wikidata_todo_rs_state/beacon_targets.json ] || cp -p ~/beacon_targets.json ~/wikidata_todo_rs_state/; } &&
  { [ ! -f ~/no_items.50K.tab ] || [ -e ~/wikidata_todo_rs_state/no_items.50K.tab ] || cp -p ~/no_items.50K.tab ~/wikidata_todo_rs_state/; } &&
  { [ ! -f ~/public_html/pasleim_projectmerge.json ] || [ -e ~/wikidata_todo_rs_state/pasleim_projectmerge.json ] || cp -p ~/public_html/pasleim_projectmerge.json ~/wikidata_todo_rs_state/; } &&
  { [ ! -f ~/public_html/pasleim_projectmerge_game.log ] || [ -e ~/wikidata_todo_rs_state/pasleim_projectmerge_game.log ] || cp -p ~/public_html/pasleim_projectmerge_game.log ~/wikidata_todo_rs_state/; } &&
  ./build.sh &&
  webservice restart &&
  echo OK
"'
