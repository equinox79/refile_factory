# 同梱する推論エンジン（llama.cpp の llama-server）を取ってきて app/engine/ に置く。
# ビルド（インストーラー作成）の前に一度実行する。版とハッシュは固定し、中身を確かめてから展開する。
#   pwsh app/scripts/fetch-engine.ps1
$ErrorActionPreference = 'Stop'

$Tag = 'b12843'
$Assets = @(
    @{ Variant = 'vulkan'; Name = "llama-$Tag-bin-win-vulkan-x64.zip"; Sha256 = '36c21a6f74695b573a9099cc78073d2b880e01c71faf43414c2bc3c1dea90826' },
    @{ Variant = 'cpu'; Name = "llama-$Tag-bin-win-cpu-x64.zip"; Sha256 = '53cc9a5e7a796398a86b0665ff07a360735ad070ee13e4fdd69f68950ff1b44c' }
)

$AppDir = Split-Path -Parent $PSScriptRoot
$EngineDir = Join-Path $AppDir 'engine'
$Cache = Join-Path ([IO.Path]::GetTempPath()) "autoname-engine-$Tag"
New-Item -ItemType Directory -Force $Cache | Out-Null

foreach ($a in $Assets) {
    $zip = Join-Path $Cache $a.Name
    if (-not (Test-Path $zip) -or (Get-FileHash $zip -Algorithm SHA256).Hash -ne $a.Sha256) {
        $url = "https://github.com/ggml-org/llama.cpp/releases/download/$Tag/$($a.Name)"
        Write-Host "download $url"
        Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing
    }
    $hash = (Get-FileHash $zip -Algorithm SHA256).Hash
    if ($hash -ne $a.Sha256) { throw "$($a.Name): SHA-256 が一致しません ($hash)" }

    # 展開は空のフォルダに。使うのは llama-server.exe と DLL、ライセンスだけ
    $tmp = Join-Path $Cache "x-$($a.Variant)"
    if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
    Expand-Archive -Path $zip -DestinationPath $tmp
    $dest = Join-Path $EngineDir $a.Variant
    if (Test-Path $dest) { Remove-Item -Recurse -Force $dest }
    New-Item -ItemType Directory -Force $dest | Out-Null
    $server = Get-ChildItem $tmp -Recurse -Filter 'llama-server.exe' | Select-Object -First 1
    if (-not $server) { throw "$($a.Name): llama-server.exe がありません" }
    Copy-Item $server.FullName $dest
    # 付属ツール（ベンチマーク・量子化など）の DLL は使わないので入れない
    $unused = 'llama-(batched-bench|bench|cli|completion|perplexity|quantize)-impl\.dll$'
    Get-ChildItem $server.DirectoryName -Filter '*.dll' | Where-Object { $_.Name -notmatch $unused } | Copy-Item -Destination $dest
    Get-ChildItem $tmp -Recurse -Include 'LICENSE*', '*.LICENSE*' | Copy-Item -Destination $dest
    Remove-Item -Recurse -Force $tmp
    Write-Host "ok  $($a.Variant): $((Get-ChildItem $dest).Count) files"
}
# llama.cpp 本体のライセンス（MIT。配布物に同梱する必要がある）
Invoke-WebRequest -Uri "https://raw.githubusercontent.com/ggml-org/llama.cpp/$Tag/LICENSE" -OutFile (Join-Path $EngineDir 'LICENSE-llama.cpp.txt') -UseBasicParsing
Set-Content -Path (Join-Path $EngineDir 'VERSION.txt') -Value "llama.cpp $Tag (https://github.com/ggml-org/llama.cpp/releases/tag/$Tag)" -Encoding utf8NoBOM
