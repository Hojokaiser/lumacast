#!/usr/bin/env python3
"""The sealed credit: credit.txt says who made this app. Its first line is a seal (RSA-4096 with SHA-512) that only the maker's private key can make.
Nobody needs that key to compile the app: the sealed file comes with the source.

  credit/seal.py check          is the file sealed by the key in credit.key?
  credit/seal.py sign [key]     seals it again after a change
"""
import os, re, subprocess, sys
top = os.path.dirname(os.path.abspath(__file__)); FILE, PUBLIC = top + '/credit.txt', top + '/credit.key'
def body(): b = open(FILE, 'rb').read(); return b.split(b'\n', 1)[1] if b.startswith(b'// ') else b
def sign(key):
    sig = subprocess.run(['openssl', 'dgst', '-sha512', '-sign', key], input=body(), stdout=subprocess.PIPE, check=True).stdout
    n = subprocess.run(['openssl', 'rsa', '-in', key, '-noout', '-modulus'], stdout=subprocess.PIPE, check=True).stdout.decode().strip().split('=')[1].lower()
    if os.path.exists(PUBLIC) and open(PUBLIC).read().strip() != n: sys.exit('This is not the key that sealed the app before.')
    b = body(); open(FILE, 'wb').write(b'// ' + sig.hex().encode() + b'\n' + b); open(PUBLIC, 'w').write(n + '\n'); check()
def check():
    first = open(FILE, 'rb').read().split(b'\n', 1)[0].decode('latin-1'); n = int(open(PUBLIC).read().strip(), 16); m = re.fullmatch(r'// ([0-9a-f]{1024})', first)
    import hashlib
    want = b'\0\1' + b'\xff' * (512 - 3 - 19 - 64) + b'\0' + bytes.fromhex('3051300d060960864801650304020305000440') + hashlib.sha512(body()).digest()
    if not m or pow(int(m[1], 16), 65537, n).to_bytes(512, 'big') != want: sys.exit('credit/credit.txt is NOT sealed: it was changed.')
    print('credit/credit.txt is sealed.')
a = sys.argv[1:]
if a == ['check']: check()
elif a[:1] == ['sign'] and len(a) < 3: sign(a[1] if a[1:] else top + '/../keys/credit.pem')
else: sys.exit(__doc__)
