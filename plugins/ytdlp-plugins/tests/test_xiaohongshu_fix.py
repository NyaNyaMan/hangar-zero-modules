import json
import os
import re
import sys
import types
import unittest
from urllib.parse import parse_qs, urlsplit


def _install_ytdlp_stubs():
    """Install minimal yt_dlp stubs when system Python lacks yt_dlp."""
    if 'yt_dlp' in sys.modules:
        return

    yt_dlp = types.ModuleType('yt_dlp')
    extractor = types.ModuleType('yt_dlp.extractor')
    common = types.ModuleType('yt_dlp.extractor.common')
    xiaohongshu = types.ModuleType('yt_dlp.extractor.xiaohongshu')
    utils = types.ModuleType('yt_dlp.utils')
    traversal = types.ModuleType('yt_dlp.utils.traversal')

    class ExtractorError(Exception):
        def __init__(self, msg, expected=False):
            super().__init__(msg)
            self.expected = expected

    class InfoExtractor:
        _VALID_URL = ''

        def __init__(self, *args, **kwargs):
            self.warnings = []

        def _match_valid_url(self, url):
            return re.match(self._VALID_URL, url)

        def _match_id(self, url):
            m = re.match(self._VALID_URL, url)
            if not m:
                raise ExtractorError(f'URL did not match: {url}')
            return m.group('id')

        def report_warning(self, msg, *args, **kwargs):
            self.warnings.append(msg)

        def url_result(self, url, ie=None, video_id=None):
            return {'_type': 'url', 'url': url, 'ie_key': ie, 'id': video_id}

    class XiaoHongShuIE(InfoExtractor):
        def __init_subclass__(cls, plugin_name=None, **kwargs):
            super().__init_subclass__(**kwargs)
            cls.plugin_name = plugin_name

        def _real_extract(self, url):
            raise AssertionError('super()._real_extract must not be called')

    def int_or_none(v=None, scale=1, **kwargs):
        if kwargs or v is None:
            def _conv(val):
                return int_or_none(val, scale=scale)
            if v is None:
                return _conv
        try:
            return int(v) // scale if scale != 1 else int(v)
        except (TypeError, ValueError):
            return None

    def float_or_none(v=None, scale=1):
        if v is None:
            def _conv(val):
                return float_or_none(val, scale=scale)
            return _conv
        try:
            return float(v) / scale
        except (TypeError, ValueError):
            return None

    def url_or_none(v):
        if isinstance(v, str) and re.match(r'^https?://', v.strip()):
            return v.strip()
        return None

    def js_to_json(s):
        return s

    def urlhandle_detect_ext(urlh, default='mp4'):
        return default

    def _traverse(obj, path):
        if isinstance(path, dict):
            res = {}
            for k, sub in path.items():
                val = _traverse(obj, sub)
                if val is not None:
                    res[k] = val
            return res
        if not isinstance(path, tuple):
            path = (path,)
        cur = obj
        for step in path:
            if cur is None:
                return None
            if callable(step):
                cur = step(cur)
            elif step is Ellipsis:
                if isinstance(cur, dict):
                    cur = list(cur.values())
                elif not isinstance(cur, list):
                    return None
                # Handle remaining steps over list items
                idx = path.index(step)
                rest = path[idx + 1:]
                if not rest:
                    return cur
                out = []
                for item in cur:
                    val = _traverse(item, rest)
                    if val is not None:
                        if isinstance(val, list) and rest[-1] is Ellipsis:
                            out.extend(val)
                        else:
                            out.append(val)
                return out
            elif isinstance(step, str):
                if isinstance(cur, dict):
                    cur = cur.get(step)
                else:
                    return None
            elif isinstance(step, tuple):
                found = None
                for alt in step:
                    val = _traverse(cur, (alt,))
                    if val is not None:
                        found = val
                        break
                cur = found
        return cur

    def traverse_obj(obj, *paths):
        for p in paths:
            val = _traverse(obj, p)
            if val is not None:
                return val
        return None

    common.InfoExtractor = InfoExtractor
    xiaohongshu.XiaoHongShuIE = XiaoHongShuIE
    utils.ExtractorError = ExtractorError
    utils.float_or_none = float_or_none
    utils.int_or_none = int_or_none
    utils.js_to_json = js_to_json
    utils.url_or_none = url_or_none
    utils.urlhandle_detect_ext = urlhandle_detect_ext
    traversal.traverse_obj = traverse_obj

    sys.modules['yt_dlp'] = yt_dlp
    sys.modules['yt_dlp.extractor'] = extractor
    sys.modules['yt_dlp.extractor.common'] = common
    sys.modules['yt_dlp.extractor.xiaohongshu'] = xiaohongshu
    sys.modules['yt_dlp.utils'] = utils
    sys.modules['yt_dlp.utils.traversal'] = traversal


_install_ytdlp_stubs()

PLUGIN_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), '..'))
if PLUGIN_ROOT not in sys.path:
    sys.path.insert(0, PLUGIN_ROOT)

from hz_cn_fixes.yt_dlp_plugins.extractor import xiaohongshu_fix as xhs
from yt_dlp.utils import ExtractorError


class _FakeUrlHandle:
    def __init__(self, url, headers=None):
        self.url = url
        self._headers = headers or {}

    def get_header(self, name):
        return self._headers.get(name)


class TestXiaohongshuFix(unittest.TestCase):
    def test_preserve_xsec_query_and_url_helpers(self):
        src = (
            'https://www.xiaohongshu.com/user/profile/1234/66f0a1b2c3d4e5f6'
            '?xsec_token=AB123=&xsec_source=pc_share&foo=bar'
        )
        normalized = xhs._normalize_profile_url(src)
        self.assertTrue(normalized.startswith('https://www.xiaohongshu.com/explore/66f0a1b2c3d4e5f6?'))
        qs = parse_qs(urlsplit(normalized).query)
        self.assertEqual(qs['xsec_token'], ['AB123='])
        self.assertEqual(qs['xsec_source'], ['pc_share'])
        self.assertEqual(qs['foo'], ['bar'])

        target = 'https://www.xiaohongshu.com/discovery/item/66f0a1b2c3d4e5f6?app_platform=android'
        merged = xhs._preserve_xsec_query(target, src)
        mqs = parse_qs(urlsplit(merged).query)
        self.assertEqual(mqs['app_platform'], ['android'])
        self.assertEqual(mqs['xsec_token'], ['AB123='])
        self.assertEqual(mqs['xsec_source'], ['pc_share'])

        swapped = xhs._alternate_note_url(
            'https://www.xiaohongshu.com/explore/66f0a1b2c3d4e5f6',
            '66f0a1b2c3d4e5f6',
            src,
        )
        self.assertTrue(swapped.startswith('https://www.xiaohongshu.com/discovery/item/66f0a1b2c3d4e5f6?'))
        sqs = parse_qs(urlsplit(swapped).query)
        self.assertEqual(sqs['xsec_token'], ['AB123='])
        self.assertEqual(sqs['xsec_source'], ['pc_share'])

    def test_replace_js_undefined_preserves_strings(self):
        raw = '{"a":undefined,"b":"undefined","c":[undefined,1],"my_undefined":undefined,"d":"x\\"undefined"}'
        replaced = xhs._replace_js_undefined(raw)
        data = json.loads(replaced)
        self.assertIsNone(data['a'])
        self.assertEqual(data['b'], 'undefined')
        self.assertEqual(data['c'], [None, 1])
        self.assertIsNone(data['my_undefined'])
        self.assertEqual(data['d'], 'x"undefined')

    def test_extract_note_desktop_and_mobile_shapes(self):
        note_id = '66f0a1b2c3d4e5f6'
        desktop_state = {
            'note': {
                'noteDetailMap': {
                    note_id: {
                        'note': {
                            'title': 'Desktop Title',
                            'video': {
                                'media': {
                                    'stream': {
                                        'h264': [{
                                            'masterUrl': 'http://sns-video-bd.xhscdn.com/stream/desktop.mp4',
                                            'backupUrls': ['https://sns-video-hw.xhscdn.com/stream/backup.mp4'],
                                            'width': 1080,
                                            'height': 1920,
                                        }]
                                    }
                                }
                            },
                        }
                    }
                }
            }
        }
        mobile_state = {
            'noteData': {
                'data': {
                    'noteData': {
                        'title': 'Mobile H5 Title',
                        'video': {
                            'media': {
                                'stream': {
                                    'h265': [{
                                        'masterUrl': '//sns-video-al.xhscdn.com/stream/mobile.mp4',
                                        'width': 720,
                                        'height': 1280,
                                    }]
                                }
                            }
                        },
                    }
                }
            }
        }

        desktop_html = f'<script>window.__INITIAL_STATE__={json.dumps(desktop_state).replace("null", "undefined")}</script>'
        parsed_desktop = xhs._extract_initial_state(desktop_html)
        note_desktop = xhs._extract_note_from_initial_state(parsed_desktop, note_id)
        fmts_desktop = xhs._extract_stream_formats_from_note(note_desktop, xhs._MEDIA_HEADERS)
        self.assertEqual(note_desktop['title'], 'Desktop Title')
        self.assertEqual(len(fmts_desktop), 2)
        self.assertEqual(fmts_desktop[0]['url'], 'http://sns-video-bd.xhscdn.com/stream/desktop.mp4')
        self.assertEqual(fmts_desktop[0]['http_headers']['Referer'], 'https://www.xiaohongshu.com/')

        mobile_html = (
            '<script>window.__INITIAL_STATE__={"flag":undefined,'
            f'"noteData":{json.dumps(mobile_state["noteData"])}'
            '}</script>'
        )
        parsed_mobile = xhs._extract_initial_state(mobile_html)
        note_mobile = xhs._extract_note_from_initial_state(parsed_mobile, note_id)
        fmts_mobile = xhs._extract_stream_formats_from_note(note_mobile, xhs._MEDIA_HEADERS)
        self.assertEqual(note_mobile['title'], 'Mobile H5 Title')
        self.assertEqual(len(fmts_mobile), 1)
        self.assertEqual(fmts_mobile[0]['url'], 'https://sns-video-al.xhscdn.com/stream/mobile.mp4')

    def test_og_video_and_xhscdn_fallbacks(self):
        html_doc = (
            '<meta property="og:video:secure_url" content="https://sns-video-hw.xhscdn.com/og/vid.mp4?sign=1&amp;t=2">'
            '<meta content="//sns-video-bd.xhscdn.com/og/vid2.mp4" property="og:video">'
            '<script>'
            'var a = "https:\\u002F\\u002Fsns-video-al.xhscdn.com\\u002Fstream\\u002Fraw.mp4?k=1&amp;v=2";'
            'var b = "https:\\/\\/sns-video-bd.xhscdn.com\\/img\\/cover.jpg";'
            '</script>'
        )
        og_fmts = xhs._extract_og_video_formats(html_doc, xhs._MEDIA_HEADERS)
        self.assertEqual(len(og_fmts), 2)
        self.assertEqual(og_fmts[0]['url'], 'https://sns-video-hw.xhscdn.com/og/vid.mp4?sign=1&t=2')
        self.assertEqual(og_fmts[1]['url'], 'https://sns-video-bd.xhscdn.com/og/vid2.mp4')

        raw_fmts = xhs._extract_xhscdn_fallback_formats(html_doc, xhs._MEDIA_HEADERS)
        urls = [f['url'] for f in raw_fmts]
        self.assertIn('https://sns-video-al.xhscdn.com/stream/raw.mp4?k=1&v=2', urls)
        self.assertFalse(any(u.endswith('.jpg') for u in urls))

    def test_diagnose_and_single_fetch_on_login_captcha_page(self):
        note_id = '66f0a1b2c3d4e5f6'
        ie = xhs._XiaoHongShuFixIE()
        calls = []
        blocked_html = (
            '<html><head><title>小红书 - 安全验证</title></head>'
            '<body>请登录后查看 captcha redcaptcha</body></html>'
        )
        final_url = 'https://www.xiaohongshu.com/website-login/captcha'

        def fake_download(url, video_id, headers=None, **kwargs):
            calls.append((url, headers))
            return blocked_html, _FakeUrlHandle(final_url)

        ie._download_webpage_handle = fake_download

        with self.assertRaises(ExtractorError):
            ie._real_extract(f'https://www.xiaohongshu.com/explore/{note_id}?xsec_token=tok')

        # Strictly one webpage fetch (no redundant double fetch or super() fallback)
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0][1]['Accept-Language'], 'zh-CN,zh;q=0.9,en;q=0.8')
        self.assertEqual(len(ie.warnings), 1)
        self.assertIn(final_url, ie.warnings[0])
        self.assertIn('小红书 - 安全验证', ie.warnings[0])
        self.assertIn('captcha/security', ie.warnings[0])
        self.assertIn('login', ie.warnings[0])

    def test_alternate_url_switch_preserves_xsec_and_succeeds(self):
        note_id = '66f0a1b2c3d4e5f6'
        ie = xhs._XiaoHongShuFixIE()
        calls = []
        empty_html = '<html><head><title>小红书</title></head><body><div>loading...</div></body></html>'
        good_html = (
            '<html><head><title>测试笔记 - 小红书</title></head><body>'
            '<script>window.__INITIAL_STATE__='
            '{"noteData":{"data":{"noteData":{"title":"Fallback OK","video":{"media":{"stream":{"h264":[{"masterUrl":"https://sns-video-bd.xhscdn.com/ok.mp4"}]}}}}}}}'
            '</script></body></html>'
        )

        def fake_download(url, video_id, headers=None, **kwargs):
            calls.append(url)
            if '/explore/' in url:
                return empty_html, _FakeUrlHandle(url)
            return good_html, _FakeUrlHandle(url)

        ie._download_webpage_handle = fake_download

        res = ie._real_extract(
            f'https://www.xiaohongshu.com/explore/{note_id}?xsec_token=abc123&xsec_source=app_share'
        )
        self.assertEqual(len(calls), 2)
        self.assertIn('/discovery/item/', calls[1])
        qs = parse_qs(urlsplit(calls[1]).query)
        self.assertEqual(qs['xsec_token'], ['abc123'])
        self.assertEqual(qs['xsec_source'], ['app_share'])
        self.assertEqual(res['title'], 'Fallback OK')
        self.assertEqual(res['formats'][0]['url'], 'https://sns-video-bd.xhscdn.com/ok.mp4')

    def test_short_link_preserves_xsec_params(self):
        ie = xhs.XiaoHongShuShortFixIE()
        seen_headers = []

        def fake_req(url, video_id, note=None, headers=None, **kwargs):
            seen_headers.append(headers)
            return _FakeUrlHandle(
                'https://www.xiaohongshu.com/discovery/item/66f0a1b2c3d4e5f6?xsec_token=t1&xsec_source=app'
            )

        ie._request_webpage = fake_req
        res = ie._real_extract('https://xhslink.com/a/xyz123')
        self.assertEqual(seen_headers[0]['Referer'], 'https://www.xiaohongshu.com/')
        qs = parse_qs(urlsplit(res['url']).query)
        self.assertEqual(qs['xsec_token'], ['t1'])
        self.assertEqual(qs['xsec_source'], ['app'])
        self.assertEqual(res['id'], '66f0a1b2c3d4e5f6')


if __name__ == '__main__':
    unittest.main()
