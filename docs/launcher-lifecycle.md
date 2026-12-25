# Friheim launcher lifecycle

Play keeps one launcher process and one game client:

1. Play atomically claims the single game slot before requesting the
   one-time ticket, so double-clicks cannot mint two tickets or start
   two clients.
2. The launcher spawns the client, records its PID for self-update
   deferral, hides its window and waits for the child in a thread.
3. While the game runs, Play, repair/reinstall, patching and manual
   patches are refused; closing the launcher window only hides it
   again instead of orphaning the game.
4. When the client exits, the waiter clears the recorded PID (only if
   it still matches), releases the game slot, restores the launcher
   window with focus and re-enables Play.

A second launcher start is refused by an advisory lock
(`.friheim-launcher.lock` in the launcher data/working directory),
including its self-update check, so payloads never swap under a
running launcher or game. The OS releases the lock when the launcher
exits.

Windows note: the elevated `ShellExecuteExW` path does not yet return
a waitable process handle, so there the launcher stays visible rather
than hiding with no way back. Linux/Flatpak is the proven path.
