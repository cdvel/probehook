---
name: reviewer
description: Reviews
hooks:
  Stop:
    - matcher: '*'
      hooks:
        - type: command
          command: project-reviewer.sh
---
Body.
