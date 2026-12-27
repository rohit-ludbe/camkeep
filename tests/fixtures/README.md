A throwaway certificate for a test in `src/kp2p.rs`. Never used by a real device. Password: test

It is packed with 3DES, because OpenSSL 3 (Linux) refuses the older RC2 that `openssl pkcs12 -legacy` uses:
`openssl pkcs12 -export -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1`
