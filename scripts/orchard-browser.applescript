-- Link handler for "wsm browser windows". Other links and failed handoffs
-- stay in the user's previous browser. Never place a link in shell arguments.
use framework "AppKit"
use scripting additions

on setting(fileName)
    set support to (current application's NSHomeDirectory() as text) & "/Library/Application Support/Orchard/"
    set valueText to current application's NSString's stringWithContentsOfFile:(support & fileName) encoding:4 |error|:(missing value)
    if valueText is missing value then return ""
    return (valueText's stringByTrimmingCharactersInSet:(current application's NSCharacterSet's whitespaceAndNewlineCharacterSet())) as text
end setting

on matchesPattern(valueText, pattern)
    set inputText to current application's NSString's stringWithString:valueText
    set resultRange to inputText's rangeOfString:pattern options:(current application's NSRegularExpressionSearch)
    return (|length| of resultRange) > 0
end matchesPattern

on signInAddress(linkText)
    if (count of linkText) > 8192 then return false
    if not my matchesPattern(linkText, "^https://auth[.]openai[.]com/oauth/authorize[?]") then return false
    if my matchesPattern(linkText, "[^!-~]|[\"#\\\\]") then return false
    if not my matchesPattern(linkText, "[?&]response_type=code(&|$)") then return false
    if not my matchesPattern(linkText, "[?&]code_challenge_method=S256(&|$)") then return false
    if not my matchesPattern(linkText, "[?&]code_challenge=[A-Za-z0-9_-]{43}(&|$)") then return false
    if my matchesPattern(linkText, "(?i)[?&](code|code_verifier|token|access_token|id_token|refresh_token|client_secret|password|error)=") then return false
    return my matchesPattern(linkText, "(?i)[?&]redirect_uri=http(:|%3a)(/|%2f){2}(localhost|127[.]0[.]0[.]1)(:|%3a)[0-9]{4,5}(/|%2f)auth(/|%2f)callback(&|$)")
end signInAddress

on handOff(linkText)
    if not my signInAddress(linkText) then return false
    set bridgeKey to my setting("agent-token")
    set bridgePort to my setting("bridge-port")
    if bridgePort is "" then set bridgePort to "47905"
    if not my matchesPattern(bridgeKey, "^[A-Za-z0-9_-]+$") then return false
    if not my matchesPattern(bridgePort, "^[0-9]{1,5}$") then return false
    if (bridgePort as integer) > 65535 then return false

    set endpoint to "http://10.0.2.2:" & bridgePort & "/" & bridgeKey & "/interop/sign-in"
    set configText to "url = " & quote & endpoint & quote & linefeed & "data-raw = " & quote & linkText & quote & linefeed
    set task to current application's NSTask's alloc()'s init()
    task's setLaunchPath:"/usr/bin/curl"
    task's setArguments:{"-q", "--silent", "--fail", "--noproxy", "*", "--max-time", "22", "--output", "/dev/null", "--write-out", "%{http_code}", "--config", "-"}
    set inputPipe to current application's NSPipe's pipe()
    set outputPipe to current application's NSPipe's pipe()
    task's setStandardInput:inputPipe
    task's setStandardOutput:outputPipe
    task's |launch|()
    set requestData to (current application's NSString's stringWithString:configText)'s dataUsingEncoding:4
    inputPipe's fileHandleForWriting()'s writeData:requestData
    inputPipe's fileHandleForWriting()'s closeFile()
    set responseData to outputPipe's fileHandleForReading()'s readDataToEndOfFile()
    task's waitUntilExit()
    set httpStatus to (current application's NSString's alloc()'s initWithData:responseData encoding:4) as text
    return (task's terminationStatus() = 0 and httpStatus = "204")
end handOff

on open location linkText
    if not (linkText starts with "https://" or linkText starts with "http://") then return
    try
        if my handOff(linkText) then return
    end try
    set ws to current application's NSWorkspace's sharedWorkspace()
    set previousID to my setting("previous-browser")
    if previousID is "" or previousID is "dev.orchard.sign-in" then set previousID to "com.apple.Safari"
    set browserURL to ws's URLForApplicationWithBundleIdentifier:previousID
    if browserURL is missing value then set browserURL to ws's URLForApplicationWithBundleIdentifier:"com.apple.Safari"
    set linkURL to current application's NSURL's URLWithString:linkText
    set options to current application's NSWorkspaceOpenConfiguration's configuration()
    ws's openURLs:{linkURL} withApplicationAtURL:browserURL configuration:options completionHandler:(missing value)
    -- The applet exits after this event. Keep its run loop alive until AppKit
    -- has sent the asynchronous open request to Launch Services.
    current application's NSRunLoop's currentRunLoop()'s runUntilDate:(current application's NSDate's dateWithTimeIntervalSinceNow:1)
end open location
