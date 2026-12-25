import html
import json
import re
from urllib.parse import parse_qsl, urlencode, urlsplit, urlunsplit

from yt_dlp.extractor.common import InfoExtractor
from yt_dlp.extractor.xiaohongshu import XiaoHongShuIE
from yt_dlp.utils import (
    ExtractorError,
    float_or_none,
    int_or_none,
    js_to_json,
    url_or_none,
    urlhandle_detect_ext,
)
from yt_dlp.utils.traversal import traverse_obj

_BROWSER_HEADERS = {
    'User-Agent': (
        'Mozilla/5.0 (Windows NT 10.0; Win64; x64) '
        'AppleWebKit/537.36 (KHTML, like Gecko) '
        'Chrome/131.0.0.0 Safari/537.36'
    ),
    'Accept': 'text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8',
    'Accept-Language': 'zh-CN,zh;q=0.9,en;q=0.8',
    'Referer': 'https://www.xiaohongshu.com/',
}

_MEDIA_HEADERS = {
    'Referer': 'https://www.xiaohongshu.com/',
    'User-Agent': _BROWSER_HEADERS['User-Agent'],
}

_XSEC_KEYS = ('xsec_token', 'xsec_source')
_NOTE_URL_RE = re.compile(r'xiaohongshu\.com/(?:explore|discovery/item)/([\da-f]+)')
_PROFILE_URL_RE = re.compile(
    r'https?://(?:www\.)?xiaohongshu\.com/user/profile/[^/]+/(?P<note_id>[\da-f]+)(?P<qs>\?[^#]*)?'
)
_INITIAL_STATE_RE = re.compile(r'window\.__INITIAL_STATE__\s*=\s*')
_META_TAG_RE = re.compile(r'<meta\b[^>]*>', re.IGNORECASE)
_META_ATTR_RE = re.compile(
    r'([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|\'([^\']*)\'|([^\s"\'=<>`]+))'
)
_TITLE_TAG_RE = re.compile(r'<title\b[^>]*>(.*?)</title>', re.IGNORECASE | re.DOTALL)
_XHSCDN_VIDEO_RE = re.compile(
    r'https?://sns-video-[a-z0-9-]+\.xhscdn\.com/[^\s"\'<>\\)]+',
    re.IGNORECASE,
)
_IMAGE_EXT_RE = re.compile(r'\.(?:jpe?g|png|webp|gif|svg)(?:$|[?#])', re.IGNORECASE)

_IDENT_PREV_RE = re.compile(r'[A-Za-z0-9_$.]')
_IDENT_NEXT_RE = re.compile(r'[A-Za-z0-9_$:]')

_ORIGIN_CDN_HOSTS = (
    'sns-video-bd.xhscdn.com',
    'sns-video-hw.xhscdn.com',
    'sns-video-al.xhscdn.com',
)

_CAPTCHA_KEYWORDS = ('captcha', 'redcaptcha', '安全验证', '滑动验证', '滑块', '验证码')
_LOGIN_KEYWORDS = ('/login', 'website-login', '请登录', '登录后查看', '扫码登录')
_UNAVAILABLE_KEYWORDS = ('/404', '页面不见了', '暂时无法浏览', '笔记不存在', '内容不存在')
_BLOCKING_FLAGS = ('captcha/security', 'login', '404/unavailable', 'image-only-note')


def _normalize_media_url(raw_url):
    if not isinstance(raw_url, str):
        return None
    cleaned = html.unescape(raw_url.strip())
    if not cleaned:
        return None
    if cleaned.startswith('//'):
        cleaned = f'https:{cleaned}'
    return url_or_none(cleaned)


def _preserve_xsec_query(target_url, *source_urls):
    """Preserve all query params on target_url and backfill xsec_token/xsec_source."""
    if not target_url:
        return target_url
    parts = urlsplit(target_url)
    params = parse_qsl(parts.query, keep_blank_values=True)
    existing_keys = {k for k, _ in params}

    for src in source_urls:
        if not src:
            continue
        src_params = parse_qsl(urlsplit(src).query, keep_blank_values=True)
        for key, value in src_params:
            if key in _XSEC_KEYS and key not in existing_keys and value:
                params.append((key, value))
                existing_keys.add(key)

    return urlunsplit((parts.scheme, parts.netloc, parts.path, urlencode(params), parts.fragment))


def _normalize_profile_url(url):
    """Convert /user/profile/<uid>/<note_id>?... to /explore/<note_id>?... preserving query."""
    mobj = _PROFILE_URL_RE.match(url or '')
    if not mobj:
        return url
    note_id = mobj.group('note_id')
    qs = mobj.group('qs') or ''
    return f'https://www.xiaohongshu.com/explore/{note_id}{qs}'


def _alternate_note_url(url, display_id, *extra_query_sources):
    """Swap /explore/<id> <-> /discovery/item/<id> while keeping query parameters."""
    if not url or not display_id:
        return None
    parts = urlsplit(url)
    explore_path = f'/explore/{display_id}'
    discovery_path = f'/discovery/item/{display_id}'
    path = parts.path.rstrip('/')
    if path == explore_path:
        new_path = discovery_path
    elif path == discovery_path:
        new_path = explore_path
    else:
        return None
    scheme = parts.scheme or 'https'
    netloc = parts.netloc or 'www.xiaohongshu.com'
    swapped = urlunsplit((scheme, netloc, new_path, parts.query, ''))
    return _preserve_xsec_query(swapped, url, *extra_query_sources)


def _replace_js_undefined(raw_js):
    """Replace bare JS `undefined` identifiers outside string literals with `null`."""
    out = []
    i = 0
    n = len(raw_js)
    quote = None
    escaped = False

    while i < n:
        ch = raw_js[i]
        if quote is not None:
            out.append(ch)
            if escaped:
                escaped = False
            elif ch == '\\':
                escaped = True
            elif ch == quote:
                quote = None
            i += 1
            continue

        if ch in ('"', "'"):
            quote = ch
            out.append(ch)
            i += 1
            continue

        if ch == 'u' and raw_js.startswith('undefined', i):
            prev_ch = raw_js[i - 1] if i > 0 else ''
            next_ch = raw_js[i + 9] if i + 9 < n else ''
            if (not prev_ch or not _IDENT_PREV_RE.match(prev_ch)) and (
                not next_ch or not _IDENT_NEXT_RE.match(next_ch)
            ):
                out.append('null')
                i += 9
                continue

        out.append(ch)
        i += 1

    return ''.join(out)


def _extract_balanced_json_object(text, start_idx):
    """Extract a balanced {...} substring starting at start_idx, respecting strings."""
    n = len(text)
    if start_idx >= n or text[start_idx] != '{':
        return None

    depth = 0
    quote = None
    escaped = False
    for i in range(start_idx, n):
        ch = text[i]
        if quote is not None:
            if escaped:
                escaped = False
            elif ch == '\\':
                escaped = True
            elif ch == quote:
                quote = None
            continue

        if ch in ('"', "'"):
            quote = ch
        elif ch == '{':
            depth += 1
        elif ch == '}':
            depth -= 1
            if depth == 0:
                return text[start_idx:i + 1]
    return None


def _extract_initial_state(webpage):
    """Extract and parse window.__INITIAL_STATE__ dict, handling JS `undefined` safely."""
    if not webpage:
        return None
    mobj = _INITIAL_STATE_RE.search(webpage)
    if not mobj:
        return None

    brace_idx = webpage.find('{', mobj.end())
    if brace_idx == -1:
        return None

    raw_obj = _extract_balanced_json_object(webpage, brace_idx)
    if not raw_obj:
        return None

    sanitized = _replace_js_undefined(raw_obj)
    for candidate in (sanitized,):
        try:
            data = json.loads(candidate)
            if isinstance(data, dict):
                return data
        except (ValueError, TypeError):
            pass

    try:
        data = json.loads(js_to_json(sanitized))
        if isinstance(data, dict):
            return data
    except (ValueError, TypeError):
        pass
    return None


def _extract_note_from_initial_state(initial_state, display_id):
    """Support both desktop noteDetailMap and Android/H5 noteData initial-state shapes."""
    if not isinstance(initial_state, dict):
        return None

    # 1. Desktop shape: initial_state.note.noteDetailMap[display_id].note
    note_detail_map = traverse_obj(initial_state, ('note', 'noteDetailMap'))
    if isinstance(note_detail_map, dict):
        exact = traverse_obj(note_detail_map, (display_id, 'note'))
        if isinstance(exact, dict) and exact:
            return exact

        for key, entry in note_detail_map.items():
            note = entry.get('note') if isinstance(entry, dict) else None
            if not isinstance(note, dict) or not note:
                continue
            if str(key) == str(display_id) or note.get('noteId') == display_id:
                return note
        for entry in note_detail_map.values():
            note = entry.get('note') if isinstance(entry, dict) else None
            if isinstance(note, dict) and any(note.get(k) for k in ('video', 'title', 'desc')):
                return note

    # 2. Android / mobile H5 shapes
    for path in (
        ('noteData', 'data', 'noteData'),
        ('noteData', 'noteData'),
        ('note', 'note'),
    ):
        candidate = traverse_obj(initial_state, path)
        if isinstance(candidate, dict) and candidate:
            return candidate

    return None


def _extract_origin_video_key(note_info):
    if not isinstance(note_info, dict):
        return None
    for path in (
        ('video', 'consumer', 'originVideoKey'),
        ('video', 'media', 'video', 'originVideoKey'),
    ):
        key = traverse_obj(note_info, path)
        if isinstance(key, str) and key.strip():
            return key.strip()
    return None


def _extract_stream_formats_from_note(note_info, media_headers):
    """Extract video formats from note_info['video'], prioritizing h264 -> h265 -> av1."""
    if not isinstance(note_info, dict):
        return []

    formats = []
    seen_urls = set()

    def add_format(raw_url, extra=None):
        norm_url = _normalize_media_url(raw_url)
        if not norm_url or norm_url in seen_urls:
            return
        seen_urls.add(norm_url)
        fmt = {
            'url': norm_url,
            'http_headers': dict(media_headers),
        }
        if extra:
            fmt.update({k: v for k, v in extra.items() if v is not None})
        formats.append(fmt)

    stream_map = traverse_obj(note_info, ('video', 'media', 'stream'))
    if isinstance(stream_map, dict):
        ordered_keys = []
        for preferred in ('h264', 'h265', 'av1'):
            if preferred in stream_map:
                ordered_keys.append(preferred)
        for key in stream_map:
            if key not in ordered_keys:
                ordered_keys.append(key)

        for codec_key in ordered_keys:
            entries = stream_map.get(codec_key)
            if not isinstance(entries, list):
                continue
            for info in entries:
                if not isinstance(info, dict):
                    continue
                format_info = traverse_obj(info, {
                    'fps': ('fps', {int_or_none}),
                    'width': ('width', {int_or_none}),
                    'height': ('height', {int_or_none}),
                    'vcodec': ('videoCodec', {str}),
                    'acodec': ('audioCodec', {str}),
                    'abr': ('audioBitrate', {int_or_none(scale=1000)}),
                    'vbr': ('videoBitrate', {int_or_none(scale=1000)}),
                    'audio_channels': ('audioChannels', {int_or_none}),
                    'tbr': ('avgBitrate', {int_or_none(scale=1000)}),
                    'format': ('qualityType', {str}),
                    'filesize': ('size', {int_or_none}),
                    'duration': ('duration', {float_or_none(scale=1000)}),
                })
                master_url = info.get('masterUrl')
                if master_url:
                    add_format(master_url, {**format_info, 'preference': 5})
                backup_urls = info.get('backupUrls')
                if isinstance(backup_urls, list):
                    for backup_url in backup_urls:
                        add_format(backup_url, {**format_info, 'preference': 3})

    # Additional mobile/legacy fallbacks inside note_info['video']
    for fallback_path in (
        ('video', 'h264'),
        ('video', 'url'),
        ('video', 'media', 'video', 'url'),
    ):
        val = traverse_obj(note_info, fallback_path)
        if isinstance(val, str):
            add_format(val, {'ext': 'mp4', 'preference': 2})
        elif isinstance(val, list):
            for entry in val:
                if isinstance(entry, str):
                    add_format(entry, {'ext': 'mp4', 'preference': 2})
                elif isinstance(entry, dict):
                    master = entry.get('masterUrl') or entry.get('url')
                    if master:
                        add_format(master, {'ext': 'mp4', 'preference': 2})
                    backups = entry.get('backupUrls')
                    if isinstance(backups, list):
                        for backup in backups:
                            add_format(backup, {'ext': 'mp4', 'preference': 1})

    return formats


def _extract_meta_values(webpage, target_keys):
    """Extract content attributes from matching <meta> tags regardless of attribute order."""
    results = []
    if not webpage:
        return results
    lowered_targets = {k.lower() for k in target_keys}
    for tag_match in _META_TAG_RE.finditer(webpage):
        attrs = {}
        for attr_match in _META_ATTR_RE.finditer(tag_match.group(0)):
            name = attr_match.group(1).lower()
            val = attr_match.group(2)
            if val is None:
                val = attr_match.group(3)
            if val is None:
                val = attr_match.group(4) or ''
            attrs[name] = html.unescape(val.strip())
        key = attrs.get('property') or attrs.get('name') or ''
        content = attrs.get('content')
        if key.lower() in lowered_targets and content:
            results.append(content)
    return results


def _extract_og_video_formats(webpage, media_headers):
    """Fallback: extract video URLs from og:video / og:video:url / og:video:secure_url."""
    formats = []
    seen = set()
    raw_urls = _extract_meta_values(
        webpage,
        ('og:video', 'og:video:url', 'og:video:secure_url'),
    )
    for idx, raw_url in enumerate(raw_urls):
        norm_url = _normalize_media_url(raw_url)
        if not norm_url or norm_url in seen or _IMAGE_EXT_RE.search(norm_url):
            continue
        seen.add(norm_url)
        formats.append({
            'format_id': f'og-video-{idx}',
            'ext': 'mp4',
            'url': norm_url,
            'preference': 1,
            'http_headers': dict(media_headers),
        })
    return formats


def _extract_xhscdn_fallback_formats(webpage, media_headers):
    """Last-resort regex extraction for escaped or raw sns-video-*.xhscdn.com URLs."""
    if not webpage:
        return []
    normalized = (
        webpage.replace('\\u002F', '/')
        .replace('\\u002f', '/')
        .replace('\\/', '/')
        .replace('&amp;', '&')
    )
    formats = []
    seen = set()
    for match in _XHSCDN_VIDEO_RE.finditer(normalized):
        candidate = match.group(0).rstrip('.,;!?)]}>"\'')
        if _IMAGE_EXT_RE.search(candidate):
            continue
        norm_url = _normalize_media_url(candidate)
        if not norm_url or norm_url in seen:
            continue
        seen.add(norm_url)
        formats.append({
            'format_id': f'xhscdn-fallback-{len(formats)}',
            'ext': 'mp4',
            'url': norm_url,
            'preference': 0,
            'http_headers': dict(media_headers),
        })
    return formats


def _extract_page_title(webpage):
    if not webpage:
        return ''
    mobj = _TITLE_TAG_RE.search(webpage)
    if not mobj:
        return ''
    raw = html.unescape(mobj.group(1))
    return re.sub(r'\s+', ' ', raw).strip()


def _diagnose_page(final_url, webpage, note_info=None):
    """Build a concise diagnostic warning string for empty/blocked Xiaohongshu pages."""
    title = _extract_page_title(webpage)
    haystack = f'{final_url or ""}\n{webpage or ""}'.lower()
    flags = []

    if any(kw.lower() in haystack for kw in _CAPTCHA_KEYWORDS):
        flags.append('captcha/security')
    if any(kw.lower() in haystack for kw in _LOGIN_KEYWORDS):
        flags.append('login')
    if any(kw.lower() in haystack for kw in _UNAVAILABLE_KEYWORDS):
        flags.append('404/unavailable')
    if isinstance(note_info, dict):
        has_images = bool(note_info.get('imageList'))
        has_video = bool(note_info.get('video'))
        if (has_images and not has_video) or note_info.get('type') == 'normal':
            flags.append('image-only-note')

    detected = ', '.join(flags) if flags else 'none'
    message = (
        '[hz_cn_fixes] XiaoHongShu extraction failed '
        f'| final_url={final_url or "<empty>"} '
        f'| title={title or "<empty>"} '
        f'| detected={detected}'
    )
    return message, flags


def _extract_title_with_fallback(note_info, webpage, display_id):
    if isinstance(note_info, dict):
        title = note_info.get('title')
        if isinstance(title, str) and title.strip():
            return title.strip()
        desc = note_info.get('desc')
        if isinstance(desc, str) and desc.strip():
            first_line = desc.strip().splitlines()[0].strip()
            if first_line:
                return first_line

    og_titles = _extract_meta_values(webpage, ('og:title',))
    if og_titles:
        return og_titles[0]

    page_title = _extract_page_title(webpage)
    if page_title:
        stripped = re.sub(r'\s*[-–—_]\s*小红书\s*$', '', page_title).strip()
        if stripped:
            return stripped

    return f'xiaohongshu_{display_id}'


class XiaoHongShuShortFixIE(InfoExtractor):
    """Resolve Xiaohongshu xhslink.com short links and profile note links."""

    IE_NAME = 'XiaoHongShuShortFix'
    IE_DESC = '小红书短链与个人主页笔记链接解析（hz_cn_fixes）'
    _VALID_URL = (
        r'https?://(?:(?:www\.)?xhslink\.com/(?P<short_id>[A-Za-z0-9/_-]+)'
        r'|(?:www\.)?xiaohongshu\.com/user/profile/[^/]+/(?P<note_id>[\da-f]+)(?P<qs>\?[^#]*)?)'
    )

    def _real_extract(self, url):
        mobj = self._match_valid_url(url)
        note_id = mobj.group('note_id')
        if note_id:
            target = _normalize_profile_url(url)
            target = _preserve_xsec_query(target, url)
            return self.url_result(target, ie='XiaoHongShu', video_id=note_id)

        short_id = mobj.group('short_id')
        urlh = self._request_webpage(
            url,
            short_id,
            note='Resolving Xiaohongshu short URL',
            headers=_BROWSER_HEADERS,
        )
        final_url = urlh.url or ''
        final_url = _normalize_profile_url(final_url)
        final_url = _preserve_xsec_query(final_url, urlh.url, url)

        match = _NOTE_URL_RE.search(final_url)
        if not match:
            self.report_warning(
                f'[hz_cn_fixes] XiaoHongShu short link did not resolve to a note URL | final_url={final_url or "<empty>"}'
            )
            raise ExtractorError(
                f'Unable to resolve Xiaohongshu note URL from redirect: {final_url}',
                expected=True,
            )
        return self.url_result(final_url, ie='XiaoHongShu', video_id=match.group(1))


class _XiaoHongShuFixIE(XiaoHongShuIE, plugin_name='hz_cn_fixes'):
    """Android-compatible Xiaohongshu extractor with multi-level fallback and diagnostics."""

    _VALID_URL = r'https?://(?:www\.)?xiaohongshu\.com/(?:explore|discovery/item)/(?P<id>[\da-f]+)'

    def _extract_formats_from_page(self, display_id, webpage):
        initial_state = _extract_initial_state(webpage)
        note_info = _extract_note_from_initial_state(initial_state, display_id)
        formats = []

        if note_info:
            origin_key = _extract_origin_video_key(note_info)
            if origin_key:
                clean_key = origin_key.lstrip('/')
                for idx, host in enumerate(_ORIGIN_CDN_HOSTS):
                    candidate = f'https://{host}/{clean_key}'
                    urlh = self._request_webpage(
                        candidate,
                        display_id,
                        note=f'Checking original no-watermark video ({host})',
                        errnote=f'Original video unavailable on {host}',
                        headers=_MEDIA_HEADERS,
                        fatal=False,
                    )
                    if urlh:
                        formats.append({
                            'format_id': f'origin-{idx}',
                            'format_note': 'no-watermark',
                            'ext': urlhandle_detect_ext(urlh, default='mp4'),
                            'filesize': int_or_none(urlh.get_header('Content-Length')),
                            'url': urlh.url,
                            'quality': 10,
                            'preference': 10,
                            'http_headers': dict(_MEDIA_HEADERS),
                        })
                        break

            formats.extend(_extract_stream_formats_from_note(note_info, _MEDIA_HEADERS))

        if not formats:
            formats.extend(_extract_og_video_formats(webpage, _MEDIA_HEADERS))
        if not formats:
            formats.extend(_extract_xhscdn_fallback_formats(webpage, _MEDIA_HEADERS))

        return note_info, formats

    def _real_extract(self, url):
        display_id = self._match_id(url)
        webpage, urlh = self._download_webpage_handle(
            url, display_id, headers=_BROWSER_HEADERS
        )
        final_url = (urlh.url if urlh else None) or url

        note_info, formats = self._extract_formats_from_page(display_id, webpage)
        diag_msg, flags = _diagnose_page(final_url, webpage, note_info)

        if not formats and not any(flag in _BLOCKING_FLAGS for flag in flags):
            alt_url = _alternate_note_url(url, display_id, final_url)
            orig_path = urlsplit(url).path.rstrip('/')
            final_path = urlsplit(final_url).path.rstrip('/')
            alt_path = urlsplit(alt_url).path.rstrip('/') if alt_url else None
            if alt_url and alt_path not in (orig_path, final_path):
                alt_res = self._download_webpage_handle(
                    alt_url,
                    display_id,
                    note='Retrying alternate Xiaohongshu note URL',
                    headers=_BROWSER_HEADERS,
                    fatal=False,
                )
                if alt_res:
                    alt_webpage, alt_urlh = alt_res
                    alt_final_url = (alt_urlh.url if alt_urlh else None) or alt_url
                    alt_note_info, alt_formats = self._extract_formats_from_page(
                        display_id, alt_webpage
                    )
                    if alt_formats:
                        webpage = alt_webpage
                        final_url = alt_final_url
                        note_info = alt_note_info
                        formats = alt_formats
                    else:
                        diag_msg, flags = _diagnose_page(
                            alt_final_url, alt_webpage, alt_note_info
                        )

        if not formats:
            self.report_warning(diag_msg)
            raise ExtractorError(
                'No video formats found for Xiaohongshu note.',
                expected=True,
            )

        thumbnails = []
        seen_thumbs = set()
        if isinstance(note_info, dict):
            for image_info in traverse_obj(note_info, ('imageList', ...)) or ():
                if not isinstance(image_info, dict):
                    continue
                thumb_meta = traverse_obj(image_info, {
                    'height': ('height', {int_or_none}),
                    'width': ('width', {int_or_none}),
                }) or {}
                for raw_thumb in traverse_obj(image_info, (('urlDefault', 'urlPre'), {str})) or ():
                    norm_thumb = _normalize_media_url(raw_thumb)
                    if norm_thumb and norm_thumb not in seen_thumbs:
                        seen_thumbs.add(norm_thumb)
                        thumbnails.append({'url': norm_thumb, **thumb_meta})

        for raw_og_img in _extract_meta_values(webpage, ('og:image',)):
            norm_thumb = _normalize_media_url(raw_og_img)
            if norm_thumb and norm_thumb not in seen_thumbs:
                seen_thumbs.add(norm_thumb)
                thumbnails.append({'url': norm_thumb})

        result = {
            'id': display_id,
            'formats': formats,
            'thumbnails': thumbnails,
            'http_headers': dict(_MEDIA_HEADERS),
            'title': _extract_title_with_fallback(note_info, webpage, display_id),
        }
        if isinstance(note_info, dict):
            result.update(traverse_obj(note_info, {
                'description': ('desc', {str}),
                'tags': ('tagList', ..., 'name', {str}),
                'uploader_id': ('user', 'userId', {str}),
                'uploader': ('user', 'nickname', {str}),
            }) or {})
        return result
