param([string]$TargetScript = (Join-Path $PSScriptRoot 'close-superseded-winget-prs.ps1'))

$ErrorActionPreference = 'Stop'

# The in-process mock handles every gh call. Unexpected calls throw, never touching GitHub.
$fixture = [pscustomobject]@{
    Author = 'fixture-submitter'
    Repo = 'fixture-org/fixture-catalog'
    Package = 'Fixture.Orchard'
    Calls = [System.Collections.Generic.List[string]]::new()
    Closed = [System.Collections.Generic.List[int]]::new()
    Mode = ''
    Listed = ''
}
Set-Item Function:gh -Value ({
    $global:LASTEXITCODE = 0
    $fixture.Calls.Add(($args -join ' '))
    if ($args[0] -eq 'api' -and $args[1] -eq 'user') { return $fixture.Author }
    if ($args[0] -eq 'pr' -and $args[1] -eq 'list') {
        if ($fixture.Mode -eq 'list-failure') { $global:LASTEXITCODE = 1 }
        return $fixture.Listed
    }
    if ($args[0] -eq 'api' -and $args[1] -eq '--paginate') {
        if ($args[2] -match '/issues/32/comments$') { return "fixture-reviewer`tUser" }
        if ($args[2] -match '/pulls/33/reviews$') { return "fixture-reviewer`tUser" }
        if ($args[2] -match '/pulls/34/comments$') { return "fixture-reviewer`tUser" }
        return @("fixture-bot`tBot", "$($fixture.Author)`tUser")
    }
    if ($args[0] -eq 'pr' -and $args[1] -eq 'close') {
        if ($args[2] -eq 0 -or $args[4] -ne $fixture.Repo -or $args[6] -ne 'Superseded by #40 (version 2.0.0).') {
            throw 'Close did not name the fixture repository and exact current replacement.'
        }
        $fixture.Closed.Add([int]$args[2])
        return
    }
    throw 'Unexpected gh command.'
}.GetNewClosure())
if ((Get-Command gh).CommandType -ne 'Function') { throw 'GitHub stub did not load.' }

function Invoke-Case([string]$Mode, [string]$Listed, [switch]$DryRun, [string]$Version = '2.0.0') {
    $fixture.Mode = $Mode
    $fixture.Listed = $Listed
    $fixture.Calls.Clear()
    $fixture.Closed.Clear()
    $caught = $null
    $output = try {
        & $TargetScript -Version $Version -PackageId $fixture.Package -Repo $fixture.Repo -DryRun:$DryRun *>&1 | Out-String
    } catch { $caught = $_.Exception.Message }
    return [pscustomobject]@{ Output = $output; Error = $caught; Closed = @($fixture.Closed); Calls = @($fixture.Calls) }
}

$older = @(
    @{ number = 31; title = "$($fixture.Package) version 1.0.0" }
    @{ number = 32; title = "$($fixture.Package) version 1.0.1" }
    @{ number = 33; title = "$($fixture.Package) version 1.0.2" }
    @{ number = 34; title = "$($fixture.Package) version 1.0.3" }
)
$withReplacement = ConvertTo-Json -Compress -InputObject @($older + @{ number = 40; title = "$($fixture.Package) version 2.0.0" })
$withoutReplacement = ConvertTo-Json -Compress -InputObject @($older + @(
    @{ number = 41; title = "$($fixture.Package) version 2.0.1" }
    @{ number = 42; title = 'Fixture.Other version 2.0.0' }
))

$failures = [System.Collections.Generic.List[string]]::new()
$result = Invoke-Case -Mode list-failure -Listed $withReplacement
if ($result.Calls.Count -ne 2 -or $result.Closed.Count -ne 0 -or $result.Error -notmatch 'list') {
    $failures.Add('List failure must stop before author lookups or any close even if stdout contains a replacement.')
}
$result = Invoke-Case -Mode no-replacement -Listed $withoutReplacement
if ($result.Error -or $result.Calls.Count -ne 2 -or $result.Closed.Count -ne 0 -or $result.Output -notmatch 'no older pull requests were closed') {
    $failures.Add('No exact replacement must leave every older pull request untouched.')
}
$result = Invoke-Case -Mode malformed -Listed '{'
if (-not $result.Error -or $result.Calls.Count -ne 2 -or $result.Closed.Count -ne 0) {
    $failures.Add('Malformed listing response must leave every older pull request untouched.')
}
$result = Invoke-Case -Mode exact -Listed $withReplacement
if ($result.Error -or ($result.Closed -join ',') -ne '31' -or
    $result.Output -notmatch 'Keeping #32' -or $result.Output -notmatch 'Keeping #33' -or $result.Output -notmatch 'Keeping #34') {
    $failures.Add('Exact replacement can close only the untouched older PR; human comments, reviews and inline comments protect the others.')
}
$result = Invoke-Case -Mode dry-run -Listed $withReplacement -DryRun
if ($result.Error -or $result.Closed.Count -ne 0 -or $result.Output -notmatch 'Would close #31.*#40' -or $result.Output -notmatch 'Keeping #32') {
    $failures.Add('Dry run reports the exact replacement and keeps human-reviewed PRs without closing any.')
}
$result = Invoke-Case -Mode prerelease -Listed $withReplacement -Version '2.0.0-rc.1'
if ($result.Error -or $result.Calls.Count -ne 0 -or $result.Closed.Count -ne 0 -or $result.Output -notmatch 'Prerelease') {
    $failures.Add('Prerelease does not access GitHub.')
}
if ($failures.Count) { throw ($failures -join [Environment]::NewLine) }
Write-Host 'Six supersession guard cases passed without GitHub access.'
