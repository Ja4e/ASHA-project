"""Agent1 infrastructure; authorization policy is deliberately unimplemented."""
import dbus
import dbus.service

from ..config.defaults import DEFAULTS

# DBUS.AGENT_IFACE registry default; dbus-python binds the exported interface
# when the class body runs, so each configured name gets its own class.
IFACE = DEFAULTS['DBUS']['AGENT_IFACE']


class PolicyUnavailable(dbus.DBusException):
    # DBUS.AGENT_CANCEL_ERROR registry default; each agent sets the configured
    # name on the raised instance (dbus-python reads the instance attribute).
    _dbus_error_name = DEFAULTS['DBUS']['AGENT_CANCEL_ERROR']


_CLASSES = {}


def agent_class(iface):
    """LifecycleAgent class exporting the agent methods under *iface*
    (DBUS.AGENT_IFACE); one cached class per interface name."""
    cls = _CLASSES.get(iface)
    if cls is not None:
        return cls

    class LifecycleAgent(dbus.service.Object):
        INTERFACE = iface

        def __init__(self, bus, path, logger, released, policy=None, cancel_error=None):
            super().__init__(bus, path)
            self.logger = logger
            self.released = released
            self.policy = policy
            self.path = path
            self.cancel_error = cancel_error or DEFAULTS['DBUS']['AGENT_CANCEL_ERROR']

        def decision(self, method, *args):
            if self.policy is None:
                self.logger.warning('[DBUS-AGENT] path=%s method=%s policy not implemented; canceling request', self.path, method)
                error = PolicyUnavailable('Agent authorization policy not implemented: ' + method)
                error._dbus_error_name = self.cancel_error
                raise error
            return self.policy.handle(method, *args)

        @dbus.service.method(iface, in_signature='', out_signature='')
        def Release(self):
            self.released()
            self.logger.info('[DBUS-AGENT] path=%s Release received', self.path)

        @dbus.service.method(iface, in_signature='', out_signature='')
        def Cancel(self):
            self.logger.info('[DBUS-AGENT] path=%s Cancel received', self.path)

        @dbus.service.method(iface, in_signature='o', out_signature='s')
        def RequestPinCode(self, device):
            return self.decision('RequestPinCode', device)

        @dbus.service.method(iface, in_signature='o', out_signature='u')
        def RequestPasskey(self, device):
            return self.decision('RequestPasskey', device)

        @dbus.service.method(iface, in_signature='ou', out_signature='')
        def RequestConfirmation(self, device, passkey):
            self.decision('RequestConfirmation', device, passkey)

        @dbus.service.method(iface, in_signature='o', out_signature='')
        def RequestAuthorization(self, device):
            self.decision('RequestAuthorization', device)

        @dbus.service.method(iface, in_signature='os', out_signature='')
        def AuthorizeService(self, device, uuid):
            self.decision('AuthorizeService', device, uuid)

        @dbus.service.method(iface, in_signature='os', out_signature='')
        def DisplayPinCode(self, device, pincode):
            self.logger.info('[DBUS-AGENT] path=%s DisplayPinCode: no display UI implemented; code omitted', self.path)

        @dbus.service.method(iface, in_signature='ouq', out_signature='')
        def DisplayPasskey(self, device, passkey, entered):
            self.logger.info('[DBUS-AGENT] path=%s DisplayPasskey: no display UI implemented; code omitted', self.path)

    LifecycleAgent.for_interface = staticmethod(agent_class)
    _CLASSES[iface] = LifecycleAgent
    return LifecycleAgent


LifecycleAgent = agent_class(IFACE)

