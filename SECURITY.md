# Security

Equinox installs updates and can use your password for the system's own `sudo`, so a mistake in it matters.

**Found a hole? Please do not open a public issue.** Use [Report a vulnerability](https://github.com/Tariq-Anjum/equinox/security/advisories/new);
only the owner can read it. Say what you did, what happened, and which version (`equinox --version`). One person looks after Equinox,
so an answer can take a few days. Only the newest version is repaired.

## What it promises

- It never runs as administrator. Only the few fixed commands in `src/admin.rs` get those rights, after your yes.
- Your password goes to `sudo` and nowhere else: not into files, logs, commands or the AI.
- Text from the internet never becomes a command. Downloads must match their SHA-256.
- The AI tool only judges. It runs closed off, without commands and without your files, and fixed rules have the last word.
- Nothing goes to an AI company before you said yes once.

## What it cannot protect you from

- A computer where another program already controls your account.
- A maker whose own release was taken over. New versions wait some days, which helps but proves nothing.
- The checksum of a download comes from the same place as the download: it shows damage and exchanged files, not a stolen account.
- An AI can be fooled by what it reads.
