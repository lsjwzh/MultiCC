#!/usr/bin/env bash
set -euo pipefail

# 在安装了完整 Xcode 的 Mac 上运行；输出给 Appetize 的独立模拟器包。
# 用法：bash app/scripts/build-ios-simulator.sh [输出目录]
# 构建不会嵌入服务器地址、登录凭据，也不会触发 App Store 发布。
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
OUTPUT_DIR="${1:-$APP_DIR/build/appetize}"
mkdir -p "$OUTPUT_DIR"
OUTPUT_DIR="$(cd "$OUTPUT_DIR" && pwd)"

for tool in flutter xcodebuild xcrun python3 ditto; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "缺少构建工具：$tool" >&2
    exit 1
  fi
done

xcodebuild -version
xcrun --sdk iphonesimulator --show-sdk-version
flutter --version

cd "$APP_DIR"
flutter pub get --enforce-lockfile
flutter build ios --simulator --debug --no-codesign --no-pub \
  --dart-define=SKIP_NOTIF_PROMPT=true

BUNDLE_PATH="$APP_DIR/build/ios/iphonesimulator/Runner.app"
export BUNDLE_PATH OUTPUT_DIR
python3 - <<'PY'
import json, os, plistlib, subprocess
from pathlib import Path

bundle = Path(os.environ['BUNDLE_PATH'])
with (bundle / 'Info.plist').open('rb') as source:
    info = plistlib.load(source)
if info.get('DTPlatformName') != 'iphonesimulator':
    raise SystemExit('构建产物不是 iOS 模拟器包，拒绝打包')
executable = bundle / info['CFBundleExecutable']
architectures = subprocess.check_output(['lipo', '-archs', str(executable)], text=True).strip().split()
if 'arm64' not in architectures:
    raise SystemExit(f'模拟器包缺少 Appetize 推荐的 arm64 架构：{architectures}')
metadata = {
    'commit': subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip(),
    'bundleId': info['CFBundleIdentifier'],
    'version': info['CFBundleShortVersionString'],
    'build': info['CFBundleVersion'],
    'platform': info['DTPlatformName'],
    'sdk': info.get('DTSDKName'),
    'architectures': architectures,
    'mode': 'debug',
    'notificationPromptSuppressed': True,
}
Path(os.environ['OUTPUT_DIR'], 'build-info.json').write_text(
    json.dumps(metadata, ensure_ascii=False, indent=2) + '\n'
)
print(json.dumps(metadata, ensure_ascii=False, indent=2))
PY

ditto -c -k --sequesterRsrc --keepParent "$BUNDLE_PATH" "$OUTPUT_DIR/multicc-ios-simulator.zip"
cd "$OUTPUT_DIR"
shasum -a 256 multicc-ios-simulator.zip > SHA256SUMS
echo "模拟器包：$OUTPUT_DIR/multicc-ios-simulator.zip"
echo '构建成功不代表远控交互已通过验收；还需安装、启动并验证输入法与手势。'
