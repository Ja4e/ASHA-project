"""Operation outcomes, not inferred device state or automatic retry policy."""
import itertools
from enum import Enum
from ..core.events import GattOperationResult

class GattOutcome(str, Enum):
    NOT_ATTEMPTED = 'NOT_ATTEMPTED'
    BACKEND_CONFIRMED = 'BACKEND_CONFIRMED'
    UNCONFIRMED = 'UNCONFIRMED'
    READBACK_OBTAINED = 'READBACK_OBTAINED'

_ids = itertools.count(1)

def request_id(source):
    return f'{source}-{next(_ids)}'

def report(events, logger, outcome, **fields):
    result = GattOperationResult(outcome=GattOutcome(outcome).value, **fields)
    logger.gatt('[GATT-OUTCOME] source=%s operation=%s request=%s mac=%s uuid=%s '
                'backend=%s elapsed=%.6f repetition=%s outcome=%s detail=%s',
                result.source, result.operation, result.request_id, result.mac,
                result.uuid, result.backend, result.elapsed, result.repetition,
                result.outcome, result.message)
    if events is not None:
        events.publish(result)
    return result

