## Ino

- Goddess that rescued Odysseus from drowning, before he stranded on the Island of the Phaeacians, Scheria.
- Tool to create version names, tags and numbers

### Why another one?

The web world knows a lot of tools to determine a version. Many of them use semantic versioning, which has benefits for libraries. Other ideas exist: dates, autoincrementing numbers, commit hashes, etc.
What Ino solves is that it is one step above a bash script and much more lightweight than a whole javascript monolith that tries to solve everything.

Ino determines multiple versions simultaneously:
- **Semantic versioning**
- **Autoincrement**
- **Commit date**
- **Commit hash**

### Where does it come in?

#### Output all versions
Run `ino` (or `ino new`) to determine and output all version formats at once.

#### Run commands with injected version environment variables
Run `ino exec <command>` to execute any command with all determined versions injected into its environment.

Example:
```bash
ino exec npm run build
```

### Commands

- `ino new` (default when run as `ino` alone): Outputs all determined versions (semantic versioning, autoincrement, commit date, commit hash).
- `ino exec <command...>`: Executes a command with all determined versions injected as environment variables.
