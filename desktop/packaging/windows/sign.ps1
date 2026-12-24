# Signs one file with Azure Artifact Signing. Tauri calls this for the program, its uninstaller and the
# setup file; the account, the certificate profile and the credentials are in the environment.
param([Parameter(Mandatory)] [string] $File)
artifact-signing-cli -e $env:AZURE_ARTIFACT_SIGNING_ENDPOINT -d SellerClaw $File
exit $LASTEXITCODE
