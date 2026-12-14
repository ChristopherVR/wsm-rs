# Respond only to Microsoft's CLA prompt on the submitting account's Orchard release PR.
param(
    [Parameter(Mandatory)][string]$Version,
    [ValidateRange(1, 30)][int]$Attempts = 12,
    [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
$repo = 'microsoft/winget-pkgs'
$author = 'ChristopherVR'
$package = 'ChristopherVR.Orchard'
$reply = '@microsoft-github-policy-service agree'
if ($Version -notmatch '^v?\d+\.\d+\.\d+$') {
    Write-Host "Skipping non-stable version."
    return
}
$Version = $Version.TrimStart('v')
$title = "$package version $Version"
$dir = "manifests/c/ChristopherVR/Orchard/$Version"
$expected = @("$dir/$package.yaml", "$dir/$package.installer.yaml", "$dir/$package.locale.en-US.yaml")

function Invoke-WingetGitHub {
    $result = gh @args
    if ($LASTEXITCODE -ne 0) { throw "GitHub CLI failed during the WinGet CLA check." }
    return $result
}

if ((Invoke-WingetGitHub api user --jq .login) -ne $author) {
    throw "The WinGet account is not $author. No CLA reply was sent."
}

for ($i = 0; $i -lt $Attempts; $i++) {
    if ($i) { Start-Sleep -Seconds 15 }
    $listing = Invoke-WingetGitHub pr list -R $repo --author $author --state open --limit 100 --json 'number,title'
    $matching = @($listing | ConvertFrom-Json | Where-Object { $_.title -ceq $title })
    if (!$matching.Count) { continue }
    if ($matching.Count -ne 1) { throw "Multiple open PRs for $title. No CLA reply was sent." }
    $number = [int]$matching[0].number
    if ($number -lt 1) { throw "Invalid WinGet PR number." }

    $pages = Invoke-WingetGitHub api --paginate --slurp "repos/$repo/issues/$number/comments?per_page=100" |
        ConvertFrom-Json -NoEnumerate
    $requested = $false
    foreach ($page in $pages) {
        foreach ($comment in $page) {
            if ($comment.user.login -eq $author -and $comment.body -match '(?im)^\s*@microsoft-github-policy-service\s+agree\b') {
                Write-Host "Already replied on $repo#$number."
                return
            }
            if ($comment.user.login -eq 'microsoft-github-policy-service[bot]' -and
                $comment.user.id -eq 77245923 -and $comment.user.type -eq 'Bot' -and
                $comment.body -match 'Template: msftbot/needsCLA\b' -and
                $comment.body -match '@ChristopherVR\b') {
                $requested = $true
            }
        }
    }
    if (!$requested) { continue }

    # Recheck the live PR and every file immediately before posting.
    $pr = Invoke-WingetGitHub pr view $number -R $repo --json 'title,state,author,headRepositoryOwner,changedFiles,files' |
        ConvertFrom-Json
    if ($pr.state -ne 'OPEN' -or $pr.title -cne $title -or $pr.author.login -ne $author -or
        $pr.headRepositoryOwner.login -ne $author -or $pr.changedFiles -ne $expected.Count -or
        $pr.files.Count -ne $expected.Count -or (Compare-Object $expected $pr.files.path -CaseSensitive)) {
        throw "WinGet PR #$number does not match the expected Orchard release. No CLA reply was sent."
    }
    if ($DryRun) {
        Write-Host "Would reply on $repo#$number with $reply"
        return
    }
    Invoke-WingetGitHub pr comment $number -R $repo --body $reply
    return
}
Write-Warning "No matching CLA request found for $title within the polling window. Check the WinGet PR for late requests."
