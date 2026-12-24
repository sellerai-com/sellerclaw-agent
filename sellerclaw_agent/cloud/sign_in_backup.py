"""Send the sign-ins only this machine holds to the cloud, which hands them back to the next one."""

from __future__ import annotations

from functools import partial

import structlog

from sellerclaw_agent.cloud.connection_client import SellerClawConnectionClient
from sellerclaw_agent.cloud.restore_after_connect import upload_copy
from sellerclaw_agent.cloud.sign_in_copies import BROWSER
from sellerclaw_agent.cloud.state_backup import build_state_backup_archive, default_openclaw_state_dir
from sellerclaw_agent.cloud.whatsapp_session_backup import get_whatsapp_session_backup_loop

_log = structlog.get_logger(__name__)


async def back_up_browser_sign_ins(client: SellerClawConnectionClient) -> None:
    build = partial(build_state_backup_archive, default_openclaw_state_dir())
    await upload_copy(BROWSER, build, client.upload_state_backup)


async def back_up_sign_ins(client: SellerClawConnectionClient) -> None:
    """The browser's sign-ins and the linked WhatsApp, best effort.

    With OpenClaw stopped the WhatsApp session holds still: the one moment a copy can be taken
    without waiting for it to settle (a freshly linked account churns for minutes). With OpenClaw
    only held it can still change; a copy caught mid-write is not sent and the last good one stays.
    """
    try:
        await back_up_browser_sign_ins(client)
    except Exception as exc:  # noqa: BLE001
        _log.warning("sign_in_backup_browser_failed", error=str(exc)[:500])
    whatsapp_backup = get_whatsapp_session_backup_loop()
    if whatsapp_backup is None:
        return
    try:
        await whatsapp_backup.upload_now()
    except Exception as exc:  # noqa: BLE001
        _log.warning("sign_in_backup_whatsapp_failed", error=str(exc)[:500])
