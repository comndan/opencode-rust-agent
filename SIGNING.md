# Android signing (stable identity)

Every APK of `com.comndan.opcoderust` from phase 3b on is signed with ONE
project keystore, so updates install over the previous build (same package +
same certificate) and keep app-private data — including the downloaded
Ubuntu/OpenCode rootfs in app storage.

- The keystore itself and its passwords are NEVER in this repository. They
  exist only as GitHub Actions secrets on this repo:
  `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`, `ANDROID_KEY_BASE64`
  (the keystore file, base64-encoded — names only; values are write-only).
- CI (`setup Android signing` in `.github/workflows/android.yml`) fails the
  build if any of those secrets is empty, restores the keystore to the
  runner's temp dir, and writes `keystore.properties` only inside the
  CI-generated Android project.
- The public signing-certificate SHA-256 fingerprint is recorded in
  `android-signing-cert.sha256`. After every build CI runs `apksigner`
  and FAILS if the APK's certificate digest differs from that file, so a
  changed/lost/rotated key can never silently reach a phone.

Recoverability: the secrets live in the repo owner's GitHub
Settings → Secrets → Actions. As long as they stay there, every future
build signs with the same identity. If the keystore/password copies are
lost everywhere, that identity cannot be recreated — the next build would
sign with a new key and Android would require an uninstall/reinstall
(data, including the downloaded rootfs, would be lost). Keep the secrets.
