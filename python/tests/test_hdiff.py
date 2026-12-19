import subprocess
from pathlib import Path

import pytest
from slick_patch import apply_hdiff, make_hdiff


@pytest.mark.parametrize('old,new', [(b'abc' * 10000, b'abc' * 9999 + b'xyz'), (b'', b'new'), (b'old', b''), (b'', b'')])
def test_hdiff_round_trip(old, new):
    patch = make_hdiff(old, new)
    assert patch.startswith(b'HDIFFSF20')
    assert apply_hdiff(old, patch, len(new)) == new
    with pytest.raises(ValueError, match='size'):
        apply_hdiff(old, patch, len(new) + 1)


def test_hdiff_limits():
    patch = make_hdiff(b'a' * 10000, b'b' * 10000, 1)
    with pytest.raises(ValueError, match='limit'):
        apply_hdiff(b'a' * 10000, patch, 10000, max_output_bytes=9999)
    with pytest.raises(ValueError):
        apply_hdiff(b'a' * 10000, patch, 10000, max_cache_bytes=0)
    with pytest.raises(ValueError):
        make_hdiff(b'', b'', 23)
    with pytest.raises(ValueError):
        apply_hdiff(b'', b'garbage', 0)


def test_hdiff_cli_interop(tmp_path):
    tools = Path(__file__).resolve().parents[2] / 'third_party' / 'hdiff'
    old, new = b'abc' * 20000, b'abc' * 19999 + b'xyz'
    (tmp_path / 'old').write_bytes(old)
    (tmp_path / 'new').write_bytes(new)
    (tmp_path / 'diff').write_bytes(make_hdiff(old, new, 1))
    subprocess.run([str(tools / 'hpatchz'), str(tmp_path / 'old'), str(tmp_path / 'diff'), str(tmp_path / 'out')], check=True, capture_output=True)
    assert (tmp_path / 'out').read_bytes() == new


def test_parallel_hdiff_calls_have_independent_decoder_state():
    from concurrent.futures import ThreadPoolExecutor
    inputs = [(bytes([i]) * 100000, bytes([i + 1]) * 100000) for i in range(8)]
    def roundtrip(pair):
        old, new = pair
        patch = make_hdiff(old, new, 1)
        with pytest.raises(ValueError):
            apply_hdiff(old, patch[:-1], len(new))
        return apply_hdiff(old, patch, len(new))
    with ThreadPoolExecutor(max_workers=4) as pool:
        assert list(pool.map(roundtrip, inputs)) == [new for _, new in inputs]
