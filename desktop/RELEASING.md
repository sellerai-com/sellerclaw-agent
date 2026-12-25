# Releasing the desktop program

The tag is the only place where the version is written: the build puts it into `Cargo.toml`.

```bash
git tag desktop-v0.2.0-beta.1 && git push origin desktop-v0.2.0-beta.1    # the testers
git tag desktop-v0.2.0 && git push origin desktop-v0.2.0                  # everybody, the commit of the last beta
```

Tag a commit of `dev` whose `desktop.yml` run is green. `desktop-release.yml` does the rest; "Re-run failed
jobs" is safe for as long as GitHub offers it.

| Release on GitHub | What it holds | Changes |
|---|---|---|
| `desktop-vX.Y.Z` | the files of one version | never |
| `desktop-latest` | `SellerClaw.dmg`, `SellerClaw-Setup.exe`, `SellerClaw.deb`, `latest.json`, and every disk of the Mac engine | with each stable version |
| `desktop-beta` | the same names for the last beta | with each beta |
| `desktop-apt` | the apt repository | with each stable version |

- **A beta signs in on staging, a stable version on production**; the workflow builds it in, and the two
  channels never update into each other. On one computer: "Remove from this computer" in the program first,
  then install the other one.
- The dashboard hands them out: staging the beta, production the stable version, each for the systems in
  `VITE_DESKTOP_APPS` of `deploy/<site>/Dockerfile.ui` in `sellerclaw`. Its deploy stops while a file it offers
  is not here, so the program is released first, and the agent it needs before that.
- The workflow makes the last three on their first use. **Never move or delete their tags**, and keep
  "immutable releases" off in the repository's settings: both would end all downloads and updates.
- The repository's "latest" release is the agent's: every release here is made with `--latest=false`.
- A system without its secrets is built unsigned. A stable version of it stays an artifact of the run and is
  not published; a beta is, and the system warns whoever opens it. The others do not wait for it. Half of a
  system's secrets stops the release.
- `get.sellerclaw.ai/mac`, `/windows` and `/linux` lead to the three files on `desktop-latest`.
- The Mac engine's disk is downloaded by the program, not shipped in it. After a change in
  `engine/lima/image/` raise `engine/lima/VERSION`: the next release builds the disk for both processors and
  publishes it before the program that names it. A published disk is never replaced: while the version stays,
  every release names the same file, whatever is in the tree.
- The build of a disk never gives the same bytes twice, so `engine/lima/image-*.json` in the tree names the
  wrong ones until the published names are committed. Releases and `desktop.yml` do not mind, they ask
  GitHub; a program built on a Mac by hand refuses such a disk. After the first release with a new
  `VERSION`: `gh run download RUN -R sellerai-com/sellerclaw-agent -p 'mac-pin-*'`, which works for 90 days,
  and commit both files to `desktop/engine/lima/`.

## Secrets

Settings → Secrets and variables → Actions of `sellerai-com/sellerclaw-agent`. The files they are made from
stay in `~/sellerclaw-signing` on the owner's computer (`chmod 700`), and an encrypted
copy in a private repository; pack it again when a file is added. None of them goes into a chat, a commit or a log.

| Secret | What it is | Where it comes from |
|---|---|---|
| `TAURI_SIGNING_PRIVATE_KEY` | signs updates for macOS and Windows | made on 25 December 2026, see below |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | its password | the same |
| `APT_GPG_PRIVATE_KEY` | signs the apt repository | made on 25 December 2026, see below |
| `APT_GPG_PASSPHRASE` | its password | the same |
| `APPLE_CERTIFICATE` | Developer ID Application certificate with its key, `.p12` in base64 | the owner's `.cer` and our key, see below |
| `APPLE_CERTIFICATE_PASSWORD` | the password of the `.p12` | chosen while making it |
| `APPLE_SIGNING_IDENTITY` | `Developer ID Application: SellerAI, Inc. (TEAMID)` | the name in the certificate |
| `APPLE_API_KEY_P8` | the content of `AuthKey_….p8`, for notarization | the owner: App Store Connect → Users and Access → Integrations → Team Keys, role Developer. Downloaded once only |
| `APPLE_API_KEY` | Key ID | the row of the same key |
| `APPLE_API_ISSUER` | Issuer ID | above the same table |
| `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` | the build's own sign-in to Azure | Entra ID → App registrations; its role on the signing account: Artifact Signing Certificate Profile Signer. The secret expires: note the date |
| `AZURE_ARTIFACT_SIGNING_ENDPOINT` | `https://<region>.codesigning.azure.net` | the signing account's page |
| `AZURE_ARTIFACT_SIGNING_ACCOUNT`, `AZURE_ARTIFACT_SIGNING_CERTIFICATE_PROFILE` | names | the same page; the profile's type is Public Trust |

Put one in: `gh secret set NAME -R sellerai-com/sellerclaw-agent < file`.

The first four are set, and their public halves are in the tree. **Do not make them again**: a program that is
installed believes only the key it came with. The commands show how they were made.

### Updates of macOS and Windows

```bash
npx @tauri-apps/cli@2.13.1 signer generate -w ~/sellerclaw-signing/updater.key
```

`updater.key` is the secret; the content of `updater.key.pub` replaces the placeholder `pubkey` in
`src-tauri/tauri.conf.json`. **A lost key means that no installed program can be updated again**: make it
before the first signed release and keep the copy.

### The apt repository

```bash
export GNUPGHOME=~/sellerclaw-signing/gnupg && mkdir -m 700 "$GNUPGHOME"
gpg --quick-generate-key 'SellerClaw packages' rsa4096 sign never
gpg --armor --export >desktop/packaging/linux/sellerclaw.asc
gpg --armor --export-secret-keys | gh secret set APT_GPG_PRIVATE_KEY -R sellerai-com/sellerclaw-agent
```

Commit `sellerclaw.asc`: with it the package brings the repository along, without it the package has no
source and is updated by hand. To change the key later, ship a version whose `sellerclaw.asc` holds the old and
the new one, and sign with the new one when everybody has it.

### Apple

```bash
cd ~/sellerclaw-signing
openssl req -new -newkey rsa:2048 -nodes -keyout apple.key -out apple.csr -subj '/CN=SellerAI, Inc.'
# the owner uploads apple.csr (Certificates → Developer ID Application, G2) and puts the .cer here
curl -O https://www.apple.com/certificateauthority/DeveloperIDG2CA.cer
openssl x509 -inform DER -in developerID_application.cer -out apple.pem
openssl x509 -inform DER -in DeveloperIDG2CA.cer -out apple-ca.pem
openssl pkcs12 -export -legacy -inkey apple.key -in apple.pem -certfile apple-ca.pem -out apple.p12
openssl base64 -A -in apple.p12 | gh secret set APPLE_CERTIFICATE -R sellerai-com/sellerclaw-agent
openssl x509 -in apple.pem -noout -subject      # the CN is APPLE_SIGNING_IDENTITY
```

`-legacy`: Apple's `security import` does not read what OpenSSL 3 writes by default. Only the account's holder
can create a Developer ID certificate.

## Before the first release

1. An agent release that has every address in `core/src/container.rs`: the program installs
   `sellerclaw-agent:latest`, and `desktop.yml` proves the program with that one.
2. The updater's key, the apt key with `sellerclaw.asc` in the tree, and the secrets above.
3. A signed beta: install it from `desktop-beta` on each system, then publish a second one and see it arrive by
   itself (macOS, Windows). Remove one of them with "Delete the application data" and one without.
4. The three redirects of `get.sellerclaw.ai`.

## Is it out

```bash
base=https://github.com/sellerai-com/sellerclaw-agent/releases/download
curl -sL $base/desktop-latest/latest.json                         # version, and a line for every system
curl -sIL $base/desktop-latest/SellerClaw.dmg | grep -i '^HTTP'    # 200 at the end; also the other two
curl -sL $base/desktop-apt/Packages.gz | zcat | grep ^Version
```

## Taking a version back

There is no way back to an older version by itself: publish the older code under a higher number. Until it is
out, `gh release delete-asset desktop-latest latest.json` stops the updates of macOS and Windows.
