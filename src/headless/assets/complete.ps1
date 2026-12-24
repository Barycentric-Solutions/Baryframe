# Makes Tab complete the words of this program in this PowerShell window: commands, options, projects, sessions, models, settings.
# For every new window, put this line into the file that $PROFILE names:
#   & {EXE} completion | Out-String | Invoke-Expression
Register-ArgumentCompleter -Native -CommandName {NAME}, ({NAME} + '.exe') -ScriptBlock {
    param($part, $line, $at)
    $said = @($line.CommandElements | Select-Object -Skip 1 | Where-Object { $_.Extent.EndOffset -lt $at } |
        ForEach-Object { if ($_.PSObject.Properties['Value']) { "$($_.Value)" } else { $_.Extent.Text } })
    # A word that began with a quote comes with both. Windows PowerShell hands on neither an empty word nor a quote within one, so the
    # last word has a mark before it.
    $said = @(@($said) + "=$("$part".Trim("'", '"'))" | ForEach-Object { $_.Replace('"', '').TrimEnd('\') } | Where-Object { $_ })
    $exe = Get-Command $line.GetCommandName() -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $exe) { $exe = {EXE} }
    $found = & $exe completion --json -- $said | Select-Object -Last 1 | ConvertFrom-Json
    if (-not $found.ok) { return }
    foreach ($one in $found.offers) {
        $word = if ($one.word -match '^[\w./:+-][\w./:=+-]*$') { $one.word } else { "'" + $one.word.Replace("'", "''") + "'" }
        [System.Management.Automation.CompletionResult]::new($word, $one.word, 'ParameterValue', $(if ($one.what) { $one.what } else { $one.word }))
    }
}
