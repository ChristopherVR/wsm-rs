# Offline fixtures. No test calls the real GitHub CLI.
$ErrorActionPreference = 'Stop'
$scriptPath = Join-Path $PSScriptRoot 'reply-winget-cla.ps1'
$fixture = @{
    title = 'ChristopherVR.Orchard version 1.2.3'
    posted = [System.Collections.Generic.List[string]]::new()
    polls = 0
}
function Start-Sleep { }
function gh {
    $global:LASTEXITCODE = 0
    $command = $args -join ' '
    switch -Wildcard ($command) {
        'api user --jq .login' {
            if ($fixture.mode -eq 'wrong-user') { return 'another-user' }
            return 'ChristopherVR'
        }
        'pr list -R microsoft/winget-pkgs --author ChristopherVR --state open --limit 100 --json number,title' {
            $fixture.polls++
            $pr = @{ title = $fixture.title; number = 45 }
            if ($fixture.mode -eq 'ambiguous') { return ConvertTo-Json -InputObject @($pr, $pr) }
            if ($fixture.mode -eq 'older') { $pr.title = 'ChristopherVR.Orchard version 1.2.2' }
            return ConvertTo-Json -InputObject @($pr)
        }
        'api --paginate --slurp repos/microsoft/winget-pkgs/issues/45/comments*' {
            if ($fixture.mode -eq 'api-failure') { $global:LASTEXITCODE = 1; return '[]' }
            $bot = @{ login = 'microsoft-github-policy-service[bot]'; type = 'Bot'; id = 77245923 }
            $prompt = @{ user = $bot; body = 'Hello @ChristopherVR, Template: msftbot/needsCLA' }
            if ($fixture.mode -eq 'impostor') { $bot.id = 7 }
            if ($fixture.mode -eq 'other-prompt') { $prompt.body = 'Hello @ChristopherVR, Template: msftbot/requiresApproval/moderator' }
            if ($fixture.mode -eq 'late' -and $fixture.polls -eq 1) { return '[[]]' }
            $response = @{ user = @{ login = 'SomeoneElse' }; body = '@microsoft-github-policy-service agree' }
            if ($fixture.mode -eq 'duplicate') { $response.user.login = 'ChristopherVR' }
            return ConvertTo-Json -Depth 6 -InputObject @(@($prompt), @($response))
        }
        'pr view 45 -R microsoft/winget-pkgs --json title,state,author,headRepositoryOwner,changedFiles,files' {
            $owner = @{ login = 'ChristopherVR' }
            $files = @('', '.locale.en-US', '.installer') | ForEach-Object {
                @{ path = "manifests/c/ChristopherVR/Orchard/1.2.3/ChristopherVR.Orchard$_.yaml" }
            }
            if ($fixture.mode -eq 'wrong-file') { $files[0].path = 'unrelated.yaml' }
            return ConvertTo-Json -Depth 5 -InputObject @{
                title = $fixture.title; state = 'OPEN'; author = $owner; headRepositoryOwner = $owner
                files = $files; changedFiles = 3
            }
        }
        'pr comment *' { $fixture.posted.Add($command); return }
        default { throw "Unexpected GitHub call: $command" }
    }
}

foreach ($mode in 'normal','late','duplicate','older','ambiguous','impostor','other-prompt','wrong-user','wrong-file','api-failure','dry-run','prerelease') {
    $fixture.mode = $mode
    $fixture.posted.Clear()
    $fixture.polls = 0
    $version = if ($mode -eq 'prerelease') { 'v1.2.3-rc.1' } else { 'v1.2.3' }
    $failed = $false
    try {
        & $scriptPath -Version $version -Attempts 2 -DryRun:($mode -eq 'dry-run') -WarningAction SilentlyContinue
    } catch {
        if ($_.Exception.Message -like 'Unexpected GitHub call*') { throw }
        $failed = $true
    }
    if ($failed -ne ($mode -in 'ambiguous','wrong-user','wrong-file','api-failure')) { throw "$mode error handling failed" }
    if ($mode -in 'normal','late') {
        if ($fixture.posted.Count -ne 1 -or $fixture.posted[0] -cne 'pr comment 45 -R microsoft/winget-pkgs --body @microsoft-github-policy-service agree') {
            throw "$mode did not send exactly one expected comment"
        }
    } elseif ($fixture.posted.Count) { throw "$mode sent an unexpected comment" }
}
Write-Host 'All 12 WinGet CLA cases passed.'
