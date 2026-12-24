import re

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
            qs = mobj.group('qs') or ''
            target = f'https://www.xiaohongshu.com/explore/{note_id}{qs}'
            return self.url_result(target, ie='XiaoHongShu', video_id=note_id)

        short_id = mobj.group('short_id')
        urlh = self._request_webpage(
            url, short_id, note='Resolving Xiaohongshu short URL'
        )
        final_url = urlh.url or ''
        if not re.search(r'xiaohongshu\.com/(?:explore|discovery/item)/[\da-f]+', final_url):
            raise ExtractorError(
                f'Unable to resolve Xiaohongshu note URL from redirect: {final_url}',
                expected=True,
            )
        return self.url_result(final_url, ie='XiaoHongShu')


class _XiaoHongShuFixIE(XiaoHongShuIE, plugin_name='hz_cn_fixes'):
    """Prioritize watermark-free originVideoKey streams across Xiaohongshu CDN hosts."""

    _VALID_URL = r'https?://(?:www\.)?xiaohongshu\.com/(?:explore|discovery/item)/(?P<id>[\da-f]+)'
    _ORIGIN_CDN_HOSTS = (
        'sns-video-bd.xhscdn.com',
        'sns-video-hw.xhscdn.com',
        'sns-video-al.xhscdn.com',
    )
    _REFERER = 'https://www.xiaohongshu.com/'

    def _real_extract(self, url):
        display_id = self._match_id(url)
        webpage = self._download_webpage(url, display_id)
        try:
            initial_state = self._search_json(
                r'window\.__INITIAL_STATE__\s*=',
                webpage,
                'initial state',
                display_id,
                transform_source=js_to_json,
            )
        except ExtractorError:
            return super()._real_extract(url)

        note_info = traverse_obj(
            initial_state, ('note', 'noteDetailMap', display_id, 'note')
        )
        if not isinstance(note_info, dict):
            return super()._real_extract(url)

        video_info = traverse_obj(note_info, ('video', 'media', 'stream', ..., ...))
        formats = []

        if origin_key := traverse_obj(
            note_info, ('video', 'consumer', 'originVideoKey', {str})
        ):
            clean_key = origin_key.lstrip('/')
            for idx, host in enumerate(self._ORIGIN_CDN_HOSTS):
                candidate = f'https://{host}/{clean_key}'
                urlh = self._request_webpage(
                    candidate,
                    display_id,
                    note=f'Checking original no-watermark video ({host})',
                    errnote=f'Original video unavailable on {host}',
                    headers={'Referer': self._REFERER},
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
                        'http_headers': {'Referer': self._REFERER},
                    })
                    break

        for info in video_info:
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
            for stream_url in traverse_obj(
                info, (('masterUrl', ('backupUrls', ...)), {url_or_none})
            ):
                formats.append({
                    'url': stream_url,
                    'http_headers': {'Referer': self._REFERER},
                    **format_info,
                })

        if not formats:
            return super()._real_extract(url)

        thumbnails = []
        for image_info in traverse_obj(note_info, ('imageList', ...)):
            thumb_meta = traverse_obj(image_info, {
                'height': ('height', {int_or_none}),
                'width': ('width', {int_or_none}),
            })
            for thumb_url in traverse_obj(
                image_info, (('urlDefault', 'urlPre'), {url_or_none})
            ):
                thumbnails.append({'url': thumb_url, **thumb_meta})

        return {
            'id': display_id,
            'formats': formats,
            'thumbnails': thumbnails,
            'http_headers': {'Referer': self._REFERER},
            'title': self._html_search_meta(['og:title'], webpage, default=None),
            **traverse_obj(note_info, {
                'title': ('title', {str}),
                'description': ('desc', {str}),
                'tags': ('tagList', ..., 'name', {str}),
                'uploader_id': ('user', 'userId', {str}),
            }),
        }
