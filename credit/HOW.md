# How an app checks its credit

- `credit.txt`: line 1 is `// ` and 1024 hex digits, the seal. All bytes after that first line break are the credit, as JSON.
- `credit.key`: the public key, as 1024 hex digits (the modulus; the exponent is 65537).
- The seal is RSA PKCS #1 v1.5 with SHA-512 over the bytes of the credit.

Build both files into the program. When it starts, check the seal. If it is wrong or missing, say "This copy was changed" and don't start. Take the
"Made with" line, the page and the coffee link from this file only, so that nothing works without it. Never change the line endings of these files.
