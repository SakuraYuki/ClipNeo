#!/bin/sh
# Usage: server/build.sh /path/to/SyncClipboard
set -eu
base=$(cd "$(dirname "$0")/.." && pwd)
work="$base/target/sc4"
mkdir -p "$work"
git -C "$1" archive e14d61e2507c4d7963a60274c56fa2caf0ed667f global.json src | tar -xf - -C "$work"
cd "$work"
cp "$base/server/ClipNeo.cs" src/SyncClipboard.Server.Core/Controllers/
python3 - <<'PY'
from pathlib import Path
def insert(filename, marker, code):
    path=Path("src/SyncClipboard.Server.Core",filename)
    s=path.read_text()
    assert s.count(marker)==1
    path.write_text(s.replace(marker,marker+"\n"+code))
insert("Web.cs","services.AddScoped<HistoryService>();","        services.AddScoped<ClipNeoStore>();")
insert("Services/History/HistoryService.cs","private static readonly SemaphoreSlim _processSem = new(1, 1);","    internal static SemaphoreSlim ClipNeoGate => _processSem;")
insert("Services/History/HistoryService.cs","var workingDir = Profile.QueryGetWorkingDir(_persistentDir, entity.Type, entity.Hash);","        if (entity.Type == ProfileType.Text && entity.IsDeleted) SyncClipboard.Server.Core.Controllers.ClipNeoStore.DeleteFormat(_persistentDir, entity.Hash);")
insert("Services/History/HistoryCleaner.cs","await historyService.SetRecordsMaxCount(options.Value.MaxSavedHistoryCount, _cts.Token);","                    await scope.ServiceProvider.GetRequiredService<SyncClipboard.Server.Core.Controllers.ClipNeoStore>().Delete(null, false, _cts.Token);")
PY
dotnet publish src/SyncClipboard.Server/SyncClipboard.Server.csproj -c Release -o "$work/local-server" -p:NuGetAudit=false
cd "$base"
cargo build --locked --release -p clipneo_thumbnail
case "$(uname -s)" in
 Darwin) lib=libclipneo_thumbnail.dylib ;;
 Linux) lib=libclipneo_thumbnail.so ;;
 *) lib=clipneo_thumbnail.dll ;;
esac
cp "target/release/$lib" "$work/local-server/"
