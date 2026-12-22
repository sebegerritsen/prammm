# Writes the Teams meetings between two times from the open Outlook desktop app as JSON.
# Run by prammm (src/outlook.rs). Doesn't start Outlook: when it isn't open, exits with 2.
param([string]$FromText, [string]$ToText, [string]$OutFile)
$ErrorActionPreference = 'Stop'

try {
    $outlook = [Runtime.InteropServices.Marshal]::GetActiveObject('Outlook.Application')
} catch {
    [Console]::Error.WriteLine('Outlook is not open')
    exit 2
}
$from = [DateTimeOffset]::Parse($FromText).LocalDateTime
$to = [DateTimeOffset]::Parse($ToText).LocalDateTime

$items = $outlook.Session.GetDefaultFolder(9).Items   # 9 = calendar
$items.IncludeRecurrences = $true
$items.Sort('[Start]')
# Restrict parses dates in the user's locale and can mix up day and month, so ask for a
# wider window in that locale and cut it exactly below.
$filter = "[Start] < '" + $to.AddDays(1).ToString('g') + "' AND [End] > '" + $from.AddDays(-1).ToString('g') + "'"

$rows = New-Object System.Collections.ArrayList
$seen = 0
foreach ($item in $items.Restrict($filter)) {
    $seen++
    if ($seen -gt 500 -or $item.Start -ge $to.AddDays(1)) { break }
    if ($item.End -le $from -or $item.Start -ge $to) { continue }
    $link = [regex]::Match([string]$item.Body, 'https://teams\.microsoft\.com/(l/meetup-join|meet)/[^\s<>"]+')
    $internal = $null
    try {
        $organizer = $item.GetOrganizer()
        if ($organizer) { $internal = ($organizer.Type -eq 'EX') }
    } catch {}
    [void]$rows.Add([ordered]@{
        title              = [string]$item.Subject
        start              = ([DateTimeOffset]$item.Start).ToString('yyyy-MM-ddTHH:mm:sszzz')
        end                = ([DateTimeOffset]$item.End).ToString('yyyy-MM-ddTHH:mm:sszzz')
        all_day            = [bool]$item.AllDayEvent
        organizer          = [string]$item.Organizer
        join_url           = $(if ($link.Success) { $link.Value } else { $null })
        organizer_internal = $internal
    })
}
$json = ConvertTo-Json -InputObject @($rows) -Depth 3 -Compress
[IO.File]::WriteAllText($OutFile, $json, (New-Object System.Text.UTF8Encoding $false))
