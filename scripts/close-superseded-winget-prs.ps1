# Closes older open ChristopherVR.Orchard pull requests in microsoft/winget-pkgs once a newer
# version has been submitted, so moderators only see the newest one.
#
# A pull request is closed only when nobody but bots and its own author has commented on it or
# reviewed it (for example only the CLA bot, the validation pipeline and the author's
# "@microsoft-github-policy-service agree"). If a moderator or anyone else has commented, it is
# left open and the reason is printed.
#
# Usage (needs the GitHub CLI, signed in as the account that submits to winget):
#   .\scripts\close-superseded-winget-prs.ps1 -Version 0.1.5 [-DryRun]
param(
    [Parameter(Mandatory)][string]$Version,
    [string]$PackageId = "ChristopherVR.Orchard",
    [string]$Repo = "microsoft/winget-pkgs",
    [switch]$DryRun
)
$ErrorActionPreference = "Stop"

# Prints "login<TAB>type" for the author of every item (comment or review) at $Path, across all pages.
function Get-Authors([string]$Path) {
    $out = gh api --paginate $Path --jq '.[] | select(.user != null) | [.user.login, .user.type] | @tsv'
    if ($LASTEXITCODE -ne 0) { throw "gh api $Path failed" }
    return @($out | Where-Object { $_ } | ForEach-Object {
        $login, $type = $_ -split "`t"
        [pscustomobject]@{ login = $login; type = $type }
    })
}

$Version = $Version.TrimStart('v')
if ($Version -match '-') { Write-Host "Prerelease $Version`: nothing to do."; exit 0 }
$current = [version]$Version

$me = gh api user --jq .login
if ($LASTEXITCODE -ne 0 -or -not $me) { throw "Could not read the signed-in GitHub account." }

$titleRe = '^' + [regex]::Escape($PackageId) + ' version (\d+(\.\d+){1,3})$'
$listing = gh pr list -R $Repo --author $me --state open --limit 100 --json number,title
if ($LASTEXITCODE -ne 0) { throw "Could not list open $PackageId pull requests in $Repo." }
$open = $listing | ConvertFrom-Json
$mine = @($open | Where-Object { $_.title -match $titleRe } | ForEach-Object {
    $null = $_.title -match $titleRe
    [pscustomobject]@{ Number = $_.number; Version = [version]$Matches[1] }
})

$newest = $mine | Where-Object { $_.Version -eq $current } | Select-Object -First 1
if (-not $newest -or $newest.Number -le 0) {
    Write-Warning "No open $PackageId pull request found for version $Version; no older pull requests were closed."
    exit 0
}
$replacement = "#$($newest.Number) (version $Version)"

$older = @($mine | Where-Object { $_.Version -lt $current })
if (-not $older) { Write-Host "No older open $PackageId pull requests."; exit 0 }

foreach ($pr in $older) {
    $people = @()
    $people += Get-Authors "repos/$Repo/issues/$($pr.Number)/comments"
    $people += Get-Authors "repos/$Repo/pulls/$($pr.Number)/reviews"
    $people += Get-Authors "repos/$Repo/pulls/$($pr.Number)/comments"
    $humans = @($people | Where-Object { $_ -and $_.type -ne "Bot" -and $_.login -ne $me } |
        ForEach-Object { $_.login } | Sort-Object -Unique)

    if ($humans) {
        Write-Host "Keeping #$($pr.Number) (version $($pr.Version)): comments or reviews from $($humans -join ', ')."
        continue
    }
    if ($DryRun) {
        Write-Host "Would close #$($pr.Number) (version $($pr.Version)), superseded by $replacement."
        continue
    }
    gh pr close $pr.Number -R $Repo --comment "Superseded by $replacement."
    if ($LASTEXITCODE -ne 0) { Write-Warning "Could not close #$($pr.Number)." } else { Write-Host "Closed #$($pr.Number) (version $($pr.Version))." }
}
