"""mcBrowser SDK: a thin client for the app's local REST API.

The local API is off by default. Switch it on in the app under **Settings,
Integrations, Local API, "Enable Local API Server"**, and copy the port and the
authentication token from that screen.

::

    from mcbrowser import McBrowserClient

    with McBrowserClient(token="...") as client:
        with client.run(profile_id, url="https://example.com") as session:
            client.agent_click(profile_id, locator={"role": "button", "name": "Sign in"})
"""

from .client import DEFAULT_HOST, DEFAULT_PORT, McBrowserClient, RunSession
from .coverage import OMITTED, OPERATIONS
from .errors import (
    BadGateway,
    Conflict,
    McBrowserAPIError,
    McBrowserConnectionError,
    McBrowserError,
    Forbidden,
    NotFound,
    PaymentRequired,
    RateLimited,
    RequestTimeout,
    ServerError,
    ServiceUnavailable,
    Unauthorized,
    ValidationError,
)

__version__ = "0.1.0"

__all__ = [
    "McBrowserClient",
    "RunSession",
    "DEFAULT_HOST",
    "DEFAULT_PORT",
    "OPERATIONS",
    "OMITTED",
    "McBrowserError",
    "McBrowserConnectionError",
    "McBrowserAPIError",
    "ValidationError",
    "Unauthorized",
    "PaymentRequired",
    "Forbidden",
    "NotFound",
    "RequestTimeout",
    "Conflict",
    "RateLimited",
    "ServerError",
    "BadGateway",
    "ServiceUnavailable",
    "__version__",
]
