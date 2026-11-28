# Development identity

`certificate.p7b` and `identity.pk8` here are a **self-signed** ECDSA P-256 identity in the
same format as an Apple MFi software identity (a degenerate PKCS#7 `SignedData` holding one
certificate, and the PKCS#8 DER private key). The subject is
`CN=IPA_DEVELOPMENT_ONLY_NOT_APPLE_ISSUED`.

It is public on purpose and worthless as a credential. **iPhones reject it**: they only
accept certificates issued by Apple's MFi certificate authority. Use it to start the
receiver, run the simulator (`crates/carplay-sim`) and the tests without real key material.

A build embeds this identity when no other is available (see `crates/carplay-mfi/build.rs`).
To embed a real identity instead, put it in `identities/offline-mfi/` or set
`CARPLAY_EMBED_IDENTITY_DIR` when building. Everything in `identities/` except this
directory is git-ignored (`.gitignore`). Never commit a real identity.

Regenerate with OpenSSL:

```sh
openssl ecparam -name prime256v1 -genkey -noout -out key.pem
openssl req -new -x509 -key key.pem -out cert.pem -days 36500 \
  -subj "/C=US/O=Development only, not Apple-issued/OU=carplay-rs dev identity/CN=IPA_DEVELOPMENT_ONLY_NOT_APPLE_ISSUED" \
  -addext "basicConstraints=critical,CA:FALSE" -addext "keyUsage=critical,digitalSignature"
openssl crl2pkcs7 -nocrl -certfile cert.pem -outform DER -out certificate.p7b
openssl pkcs8 -topk8 -nocrypt -in key.pem -outform DER -out identity.pk8
rm key.pem cert.pem
```
