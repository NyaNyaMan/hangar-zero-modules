import hashlib
import json
import re
import time
import urllib.parse
import uuid

from yt_dlp.extractor.common import InfoExtractor
from yt_dlp.extractor.tiktok import DouyinIE
from yt_dlp.utils import ExtractorError
from yt_dlp.utils.traversal import traverse_obj


class DouyinShortFixIE(InfoExtractor):
    """Resolve Douyin short links and share/note URLs into canonical /video/<id> URLs."""

    IE_NAME = 'DouyinShortFix'
    IE_DESC = '抖音短链与图文笔记解析（hz_cn_fixes）'
    _VALID_URL = (
        r'https?://(?:(?P<short_host>v\.douyin\.com)/(?P<short_id>[A-Za-z0-9_-]+)'
        r'|(?:www\.)?iesdouyin\.com/share/(?:video|note)/(?P<ies_id>[0-9]+)'
        r'|(?:www\.)?douyin\.com/note/(?P<note_id>[0-9]+)'
        r'|(?:www\.)?douyin\.com/[^?#]*[?&]modal_id=(?P<modal_id>[0-9]+))'
    )

    def _real_extract(self, url):
        mobj = self._match_valid_url(url)
        video_id = (
            mobj.group('ies_id')
            or mobj.group('note_id')
            or mobj.group('modal_id')
        )
        if not video_id:
            short_id = mobj.group('short_id')
            urlh = self._request_webpage(
                url, short_id, note='Resolving Douyin short URL'
            )
            final_url = urlh.url or ''
            id_match = re.search(
                r'/(?:video|note|share/video|share/note)/(?P<id>[0-9]+)|[?&]modal_id=(?P<mid>[0-9]+)',
                final_url,
            )
            if not id_match:
                raise ExtractorError(
                    f'Unable to resolve Douyin video ID from redirected URL: {final_url}',
                    expected=True,
                )
            video_id = id_match.group('id') or id_match.group('mid')

        canonical_url = f'https://www.douyin.com/video/{video_id}'
        return self.url_result(canonical_url, ie='Douyin', video_id=video_id)


class _DouyinFixIE(DouyinIE, plugin_name='hz_cn_fixes'):
    """Override built-in DouyinIE with x-secsdk-web-signature signing (ref yt-dlp PR #17826)."""

    _SEC_SALT = 'A96D855A08C0A9707F8BEF0D9A527E4E'
    _REQUIRED_COOKIES = (
        'passport_csrf_token',
        'ttwid',
    )
    _AID = 6383  # aweme_general
    _CSRF = uuid.uuid4().hex

    def _get_ttwid(self):
        self._request_webpage(
            f'{self._WEBPAGE_HOST}ttwid/register',
            None,
            note='Registering Douyin ttwid cookie',
            data=json.dumps({
                'aid': self._AID,
                'service': 'www.douyin.com',
            }).encode(),
            headers={
                'content-type': 'application/json',
            },
            fatal=False,
        )
        cookie = self._get_cookies(self._WEBPAGE_HOST).get('ttwid')
        return cookie.value if cookie else None

    def check_and_get_required_cookies(self):
        for rc in self._REQUIRED_COOKIES:
            if self._get_cookies(self._WEBPAGE_HOST).get(rc):
                continue
            cookie = self._get_ttwid() if rc == 'ttwid' else self._CSRF
            if not cookie:
                raise ExtractorError('Unable to generate required Douyin cookies')
            self._set_cookie('.douyin.com', rc, cookie)

    def _get_uifid(self):
        uifid_cookie_names = (
            'uifid',
            'uifid_temp',
            'uifidtemp',
            'UIFID',
            'UIFID_TEMP',
            'UIFIDTEMP',
        )
        uifid = traverse_obj(
            self._get_cookies(self._WEBPAGE_HOST),
            (uifid_cookie_names, 'value'),
            get_all=False,
        )
        if not uifid:
            urlh = self._request_webpage(
                self._WEBPAGE_HOST,
                None,
                note='Fetching Douyin trace header for uifid',
                fatal=False,
            )
            if urlh:
                return urlh.headers.get('x-tt-trace-host') or ''
            return ''
        return uifid

    def _sign_query(self, query):
        salt = self._SEC_SALT
        uifid = self._get_uifid()
        timestamp = str(int(time.time()))
        signed = {**query, 'uifid': uifid, 'timestamp': timestamp}
        encoded_query = urllib.parse.urlencode(signed)
        secsdk_signature = hashlib.md5(
            f'{uifid}_{timestamp}_{salt}_{encoded_query}'.encode()
        ).hexdigest()
        return {**signed, 'x-secsdk-web-signature': secsdk_signature}

    def _get_aweme_detail(self, video_id):
        return traverse_obj(
            self._download_json(
                'https://www.douyin.com/aweme/v1/web/aweme/detail/',
                video_id,
                'Downloading web detail JSON',
                'Failed to download web detail JSON',
                query=self._sign_query({'aweme_id': video_id, 'aid': self._AID}),
                fatal=False,
            ),
            ('aweme_detail', {dict}),
        )

    def _real_extract(self, url):
        video_id = self._match_id(url)
        self.check_and_get_required_cookies()
        aweme_detail = self._get_aweme_detail(video_id)
        if not aweme_detail:
            raise ExtractorError(
                'Fresh cookies (not necessarily logged in) are needed',
                expected=not self._get_cookies(self._WEBPAGE_HOST).get('s_v_web_id'),
            )

        info = self._parse_aweme_video_app(aweme_detail)
        headers = {**(info.get('http_headers') or {}), 'Referer': self._WEBPAGE_HOST}
        return {**info, 'http_headers': headers}
