#!/usr/bin/env bash
# Mutación de la suite completa. Es costoso: se ejecuta a mano o desde
# workflow_dispatch, no en cada pull request.
set -euo pipefail

cargo mutants --no-shuffle --timeout 120 --build-timeout 300
