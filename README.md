## Ino 

- Goddess that rescued Odysseus from drowning, before he stranded on the Island of the Phaeacians, Scheria.
- Tool to create version names, tags and numbers


### Why another one? 

The web world knows a lot of tools to determine a version. Many of them use semantic versioning, which has benefits for Libraries. Other ideas exist, dates, commit hashes etc...
What Ino solves is that it is one step above a bash script and much more lightweight than a whole javascript monolith that tries to solve everything.

### Where does it come in?

#### Maybe directly after the commit:

1. Run Ino commit (Makes a commit with a message from the user and creates a new version from it directly)
3. Run your artifact build step with INO_NEW_VERSION

#### Maybe without a commit

1. Write code 
2. Commit the code with a message
3. Run Ino release (for example: creates a version from the commit, or from a configuration)
4. Run your artifact build step with INO_NEW_VERSION

### Commands

ino commit (default if run as ino onyl)
ino release


