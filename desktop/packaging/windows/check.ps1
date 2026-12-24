# Fails unless every given file carries a valid, timestamped signature of ours.
param([Parameter(Mandatory, ValueFromRemainingArguments)] [string[]] $Files)
$ErrorActionPreference = 'Stop'
foreach ($file in $Files) {
    $signature = Get-AuthenticodeSignature $file
    $signature | Format-List Path, Status, StatusMessage, SignerCertificate, TimeStamperCertificate
    if ($signature.Status -ne 'Valid') { throw "$file is not signed: $($signature.Status)" }
    if (-not $signature.TimeStamperCertificate) { throw "$file has no timestamp: its signature ends with the certificate" }
    if ($signature.SignerCertificate.Subject -notmatch 'SellerAI') { throw "$file is signed by somebody else" }
}
