# 解析ログ（%LOCALAPPDATA%\autoname\logs\analysis.jsonl）の集計。
# 判定できなかった（保持）・失敗したファイルの理由と、提案を手直しされた例を一覧にする。
#   pwsh app/scripts/analysis-report.ps1              # 直近30日
#   pwsh app/scripts/analysis-report.ps1 -Days 0      # 全期間
#   pwsh app/scripts/analysis-report.ps1 -Csv out.csv # 解析1件1行で書き出す（Excel で見る用）
param(
    [int]$Days = 30,
    [int]$Top = 15,
    [string]$Csv = '',
    [string]$Log = (Join-Path $env:LOCALAPPDATA 'autoname\logs')
)
$ErrorActionPreference = 'Stop'

$files = @('analysis.1.jsonl', 'analysis.jsonl') | ForEach-Object { Join-Path $Log $_ } | Where-Object { Test-Path $_ }
if (-not $files) { "ログがありません: $Log"; return }
$since = if ($Days -gt 0) { [DateTimeOffset]::UtcNow.AddDays(-$Days).ToUnixTimeSeconds() } else { 0 }
$rows = foreach ($f in $files) {
    foreach ($line in [IO.File]::ReadLines($f)) {
        if (-not $line) { continue }
        try { $r = $line | ConvertFrom-Json } catch { continue }
        if ($r.when -ge $since) { $r }
    }
}
$when = { param($t) [DateTimeOffset]::FromUnixTimeSeconds($t).LocalDateTime.ToString('MM-dd HH:mm') }
$an = @($rows | Where-Object event -eq 'analyzed')
$applied = @($rows | Where-Object event -eq 'applied')
# 詳細ログから、抽出した文字数とモデルの出力を拾う
$step = { param($r, $prefix) ($r.steps | Where-Object { $_ -like "$prefix*" } | Select-Object -First 1) }

"== 解析ログ（$(if ($Days -gt 0) { "直近 $Days 日" } else { '全期間' })）: 解析 $($an.Count) 件 / 適用 $($applied.Count) 件"
''
'-- 結果の内訳'
$an | Group-Object outcome | Sort-Object Count -Descending |
    ForEach-Object { '{0,-8} {1,5} 件 ({2:P0})' -f $_.Name, $_.Count, ($_.Count / [math]::Max(1, $an.Count)) }
''
'-- 拡張子ごと（判定できず = hold）'
$an | Group-Object ext | Sort-Object Count -Descending | ForEach-Object {
    $g = $_.Group
    [pscustomobject]@{
        拡張子   = if ($_.Name) { $_.Name } else { '(なし)' }
        件数     = $g.Count
        改名提案 = @($g | Where-Object outcome -eq 'rename').Count
        判定できず = @($g | Where-Object outcome -eq 'hold').Count
        失敗     = @($g | Where-Object outcome -eq 'failed').Count
        '平均秒'  = [math]::Round(($g | Measure-Object ms -Average).Average / 1000, 1)
    }
} | Format-Table -AutoSize | Out-String -Width 200
'-- 判定できなかった理由'
$an | Where-Object outcome -eq 'hold' | Group-Object reason | Sort-Object Count -Descending | Select-Object -First $Top |
    ForEach-Object { '{0,4} 件  {1}' -f $_.Count, $_.Name }
''
'-- 失敗の理由'
$an | Where-Object outcome -eq 'failed' | Group-Object { ($_.reason -split "`n")[0] } | Sort-Object Count -Descending | Select-Object -First $Top |
    ForEach-Object { '{0,4} 件  {1}' -f $_.Count, $_.Name }
''
"-- 判定できず・失敗の最近 $Top 件（抽出 = 読めた本文 / 出力 = モデルの答え）"
$an | Where-Object outcome -in 'hold', 'failed' | Sort-Object when -Descending | Select-Object -First $Top | ForEach-Object {
    $ex = & $step $_ '抽出'
    $out = & $step $_ 'モデル出力'
    '{0}  {1}  [{2}] {3}' -f (& $when $_.when), $_.name, $_.outcome, $_.reason
    if ($ex) { '      ' + $ex }
    if ($out) { '      ' + ($out.Substring(0, [math]::Min(220, $out.Length))) }
}
''
"-- 確度が低めの提案（70% 未満）"
$an | Where-Object { $_.outcome -eq 'rename' -and $_.score -lt 70 } | Sort-Object score | Select-Object -First $Top |
    ForEach-Object { '{0,3}%  {1} → {2}   理由: {3}' -f $_.score, $_.name, $_.suggestion, ($_.reasons -join ' / ') }
''
"-- 名前を手直しして適用したもの（提案 → 実際の名前）"
$applied | Where-Object edited | Sort-Object when -Descending | Select-Object -First $Top |
    ForEach-Object { '{0}  {1}  →  {2}' -f (& $when $_.when), $_.suggestion, $_.final }
$dm = @($applied | Where-Object destManual).Count
if ($dm) { ''; "振り分け先を手で変えて適用: $dm 件" }

if ($Csv) {
    $an | ForEach-Object {
        [pscustomobject]@{
            日時 = & $when $_.when; ファイル = $_.name; 拡張子 = $_.ext; 結果 = $_.outcome; 理由 = $_.reason
            確度 = $_.score; 提案 = $_.suggestion; 種別 = $_.fields.type; 日付 = $_.fields.date; 発行元 = $_.fields.org
            要約 = if ($_.fields) { $_.fields.summary } else { $_.summary }; 経路 = $_.via; モデル = $_.model; 秒 = [math]::Round($_.ms / 1000, 1)
            抽出 = & $step $_ '抽出'; 出力 = & $step $_ 'モデル出力'; 場所 = $_.file
        }
    } | Export-Csv -Path $Csv -NoTypeInformation -Encoding utf8BOM
    ''
    "CSV に書き出しました: $Csv"
}
