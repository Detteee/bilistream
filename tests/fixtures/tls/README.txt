Synthetic TLS fixtures

`ca.der`, `localhost.der` and `localhost-key.der` are a synthetic P-256 root,
leaf certificate and PKCS#8 server key generated only for loopback TLS tests.
The leaf identifies `localhost` and `127.0.0.1`; they have no production use.

Generate replacements with OpenSSL:

```sh
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out ca-key.pem
openssl req -x509 -new -key ca-key.pem -out ca.pem -days 7300 \
  -subj '/CN=Bilistream synthetic TLS test CA' \
  -addext basicConstraints=critical,CA:TRUE \
  -addext keyUsage=critical,keyCertSign,cRLSign
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out localhost-key.pem
openssl req -new -key localhost-key.pem -out localhost.csr -subj /CN=localhost
cat > localhost.ext <<'EOF'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
EOF
openssl x509 -req -in localhost.csr -CA ca.pem -CAkey ca-key.pem \
  -CAcreateserial -out localhost.pem -days 7300 -sha256 -extfile localhost.ext
openssl x509 -in ca.pem -outform DER -out ca.der
openssl x509 -in localhost.pem -outform DER -out localhost.der
openssl pkcs8 -topk8 -nocrypt -in localhost-key.pem -outform DER -out localhost-key.der
```
