"""将仓库维护的轮询脚本安装到迁移批次。用法：python3 batch_scripts.py <批次目录>。"""
import argparse
import os
from pathlib import Path
import re
import tempfile


SCRIPTS = ('batch_scripts.py', 'batch_wakeups.py', 'observe-release.py',
           'release-on-terminal.py', 'launch-next.py')


def batch_number(directory):
    match = re.fullmatch(r'multicc-batch([0-9]+)-.+', directory.name)
    if not match:
        raise ValueError(f'无法识别批次目录 {directory}')
    return int(match[1])


def next_directory(directory):
    # prepare-next.py 在准备好基线与调用图后写入这个指针。
    pointer = Path(f'/tmp/multicc-b51-b{batch_number(directory) + 1}-logdir')
    following = Path(pointer.read_text().strip())
    if batch_number(following) != batch_number(directory) + 1:
        raise ValueError('下一批目录与批次编号不一致')
    return following


def install(directory, source):
    batch_number(directory)
    files = [(directory / name, (source / name).read_bytes()) for name in SCRIPTS]
    for path, content in files:
        compile(content, str(path), 'exec')
    for path, content in files:
        if path.is_file() and path.read_bytes() == content:
            continue
        with tempfile.NamedTemporaryFile(dir=directory, delete=False) as f:
            f.write(content)
        os.replace(f.name, path)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory', type=Path, help='已有的迁移批次目录')
    directory = parser.parse_args().directory.resolve()
    if not (directory / 'baseline.sha').is_file():
        parser.error('批次目录缺少 baseline.sha')
    install(directory, Path(__file__).resolve().parent)
