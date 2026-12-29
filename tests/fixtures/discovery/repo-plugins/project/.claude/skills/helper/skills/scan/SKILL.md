---
name: scan
hooks:
  PreToolUse:
    - hooks:
        - type: command
          command: helper-scan.sh
---
