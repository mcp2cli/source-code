# Fail if a Windows executable needs the Visual C++ runtime (VCRUNTIME140.dll,
# MSVCP140.dll) or the Universal C runtime DLLs (api-ms-win-crt-*, ucrtbase).
# A clean Windows install has neither, and GitHub's runners have both, so a
# `--version` run on the runner does not show it. .cargo/config.toml links the
# C runtime statically; this checks that it did.
#
#   pwsh tools/release/check-windows-exe.ps1 target/release/mcp2cli.exe
param([Parameter(Mandatory)][string]$Path)
$ErrorActionPreference = 'Stop'

$bytes = [System.IO.File]::ReadAllBytes((Resolve-Path $Path))
function U16([int]$at) { [System.BitConverter]::ToUInt16($bytes, $at) }
function U32([int]$at) { [System.BitConverter]::ToUInt32($bytes, $at) }

$pe = U32 0x3C
if ((U32 $pe) -ne 0x4550) { throw "$Path is not a PE file" }
$coff = $pe + 4
$sections = U16 ($coff + 2)
$optional = $coff + 20
$magic = U16 $optional
$directories = switch ($magic) { 0x20b { $optional + 112 } 0x10b { $optional + 96 } default { throw "unknown PE optional header $magic" } }
$sectionTable = $optional + (U16 ($coff + 16))

function Offset([uint32]$rva) {
    for ($i = 0; $i -lt $sections; $i++) {
        $s = $sectionTable + 40 * $i
        $va = U32 ($s + 12)
        $size = [Math]::Max((U32 ($s + 8)), (U32 ($s + 16)))
        if ($rva -ge $va -and $rva -lt $va + $size) { return [int]($rva - $va + (U32 ($s + 20))) }
    }
    throw "RVA $rva is in no section"
}
function Name([uint32]$rva) {
    $at = Offset $rva
    $end = [Array]::IndexOf($bytes, [byte]0, $at)
    [System.Text.Encoding]::ASCII.GetString($bytes, $at, $end - $at)
}

# Directory 1: imports (20-byte descriptors, name RVA at 12). Directory 13:
# delay-load imports (32-byte descriptors, name RVA at 4).
$dlls = @()
foreach ($d in @(@{ Index = 1; Size = 20; Name = 12 }, @{ Index = 13; Size = 32; Name = 4 })) {
    $rva = U32 ($directories + 8 * $d.Index)
    if ($rva -eq 0) { continue }
    for ($at = Offset $rva; ; $at += $d.Size) {
        $nameRva = U32 ($at + $d.Name)
        if ($nameRva -eq 0) { break }
        $dlls += Name $nameRva
    }
}
if ($dlls.Count -eq 0) { throw "found no imported DLLs in $Path; the check cannot be trusted" }

"$Path imports: $($dlls -join ', ')"
$runtime = $dlls | Where-Object { $_ -match '^(vcruntime|msvcp|ucrtbase|api-ms-win-crt-)' }
if ($runtime) { throw "$Path needs the C runtime DLLs $($runtime -join ', '); build with -C target-feature=+crt-static" }
