"""Private-bus BlueZ simulator. No Bluetooth hardware is accessed."""
import asyncio
import os
import sys
from dbus_next.aio import MessageBus
from dbus_next import Message, MessageType, DBusError, PropertyAccess
from dbus_next.service import ServiceInterface, method, dbus_property

MAC = '0A:0B:0C:0D:0E:81'
ADAPTER = os.environ.get('ASHA_TEST_ADAPTER', '/org/bluez/hci0')
PATH = ADAPTER + '/dev_0A_0B_0C_0D_0E_81'
mode = sys.argv[2]

class Adapter(ServiceInterface):
    def __init__(self):
        super().__init__('org.bluez.Adapter1')
        self.scanning = False
        self.powered = mode not in ('startup', 'power')
        self.power_state = 'on' if self.powered else ('off' if mode == 'power' else 'off-enabling')
        self._startup_armed = False
    def _arm_startup_transition(self):
        # 'startup' mode: the adapter reports off-enabling until it is first looked at,
        # then turns on 2 s later (wait_until_ready in the runner has a 3 s budget).
        # A timer started at process launch (0.6 s) raced the runner's own setup time:
        # when that exceeded the timer, the runner's first read already saw 'on' and its
        # "off-enabling was observed" assertion failed in about 1 run in 20.
        if mode == 'startup' and not self._startup_armed:
            self._startup_armed = True
            asyncio.get_running_loop().call_later(2.0, lambda: self.TestPower(True))
    @method()
    def TestPower(self, powered: 'b'):
        self.powered = powered
        self.power_state = 'on' if powered else 'off'
        if not powered:
            self.scanning = False
        self.emit_properties_changed({'Powered': self.powered,
                                      'PowerState': self.power_state,
                                      'Discovering': self.scanning})
    @dbus_property(access=PropertyAccess.READWRITE)
    def Powered(self) -> 'b':
        self._arm_startup_transition()
        return self.powered
    @Powered.setter
    def Powered(self, value: 'b'):
        if value:
            self.power_state = 'off-enabling'
            self.emit_properties_changed({'PowerState': self.power_state})
            asyncio.get_running_loop().call_later(.3, lambda: self.TestPower(True))
        else:
            self.TestPower(False)
    @dbus_property(access=PropertyAccess.READ)
    def PowerState(self) -> 's':
        self._arm_startup_transition()
        return self.power_state
    @method()
    def StartDiscovery(self):
        if not self.powered:
            raise DBusError('org.bluez.Error.NotReady', 'Adapter off')
        if self.scanning:
            raise DBusError('org.bluez.Error.InProgress', 'Already discovering')
        self.scanning = True
        self.emit_properties_changed({'Discovering': True})
    @method()
    def StopDiscovery(self):
        self.scanning = False
        self.emit_properties_changed({'Discovering': False})
    @dbus_property(access=PropertyAccess.READ)
    def Discovering(self) -> 'b':
        return self.scanning

class Advertising(ServiceInterface):
    def __init__(self):
        super().__init__('org.bluez.LEAdvertisingManager1')
    @method()
    def RegisterAdvertisement(self, path: 'o', options: 'a{sv}'):
        pass  # handled below to obtain the caller's unique bus name
    @method()
    def UnregisterAdvertisement(self, path: 'o'):
        pass

class Device(ServiceInterface):
    def __init__(self):
        super().__init__('org.bluez.Device1')
        self.connected = False
        self.paired = False
        self.pair_calls = 0
    @dbus_property(access=PropertyAccess.READ)
    def Address(self) -> 's':
        return MAC
    @dbus_property(access=PropertyAccess.READ)
    def Name(self) -> 's':
        return 'AudioStream Adapter'
    @dbus_property(access=PropertyAccess.READ)
    def Connected(self) -> 'b':
        return self.connected
    @dbus_property(access=PropertyAccess.READ)
    def ServicesResolved(self) -> 'b':
        return self.connected
    @dbus_property(access=PropertyAccess.READ)
    def Paired(self) -> 'b':
        return self.paired
    @method()
    async def Pair(self):
        self.pair_calls += 1
        await asyncio.sleep(.6)
        if self.pair_calls == 1:
            raise DBusError('org.bluez.Error.ConnectionAttemptFailed', 'Connection failed')
        self.connected = True
        self.paired = True
    @method()
    async def Connect(self):
        await asyncio.sleep(20 if mode == 'hang' else .6)
        if mode == 'abort':
            raise DBusError('org.bluez.Error.Failed', 'le-connection-abort-by-local')
        self.connected = True
        self.emit_properties_changed({'Connected': True, 'ServicesResolved': True})
    @method()
    def Disconnect(self):
        self.connected = False
        self.emit_properties_changed({'Connected': False, 'ServicesResolved': False})

class TestCharacteristic(ServiceInterface):
    def __init__(self):
        super().__init__('org.bluez.GattCharacteristic1')
        self.value = b''
        self.writes = 0
        self.reads = 0
    @dbus_property(access=PropertyAccess.READ)
    def UUID(self) -> 's':
        return '00e4ca9e-ab14-41e4-8823-f9e70c7e91df'
    @method()
    def WriteValue(self, value: 'ay', options: 'a{sv}'):
        self.value = value
        self.writes += 1
    @method()
    def ReadValue(self, options: 'a{sv}') -> 'ay':
        self.reads += 1
        return self.value
    @method()
    def TestReadCount(self) -> 'u':
        return self.reads
    @method()
    def TestWriteCount(self) -> 'u':
        return self.writes

class AgentManager(ServiceInterface):
    def __init__(self):
        super().__init__('org.bluez.AgentManager1')
        self.registered = False
        self.events = []
        self.registrations = 0
        self.unregistrations = 0
    @method()
    def RegisterAgent(self, path: 'o', capability: 's'):
        pass  # Intercepted below to exercise exported Agent1 callback.
    @method()
    def UnregisterAgent(self, path: 'o'):
        assert self.registered and path == '/org/asha_manager/agent'
        self.registered = False
        self.unregistrations += 1
    @method()
    def TestEvents(self) -> 'as':
        return self.events
    @method()
    def TestCounts(self) -> 'uu':
        return [self.registrations, self.unregistrations]

async def main():
    bus = await MessageBus(bus_address=sys.argv[1]).connect()
    agent_manager = AgentManager()
    bus.export('/org/bluez', agent_manager)
    adapter = Adapter()
    bus.export(ADAPTER, adapter)
    bus.export(ADAPTER, Advertising())
    bus.export(PATH, Device())
    bus.export(PATH + '/service001/char001', TestCharacteristic())
    async def register(msg):
        answer = await bus.call(Message(destination=msg.sender, path=msg.body[0],
            interface='org.freedesktop.DBus.Properties', member='GetAll',
            signature='s', body=['org.bluez.LEAdvertisement1']))
        if answer.message_type == MessageType.ERROR:
            bus.send(Message.new_error(msg, 'org.bluez.Error.Failed', 'GetAll failed'))
            return
        assert answer.body[0]['Type'].value == 'peripheral'
        assert answer.body[0]['ServiceUUIDs'].value
        await asyncio.sleep(.6)
        bus.send(Message.new_method_return(msg))
    async def register_agent(msg):
        assert msg.body == ['/org/asha_manager/agent', 'NoInputNoOutput']
        if mode == 'agenthang':
            await asyncio.sleep(30)
            return
        if mode == 'agentfail':
            bus.send(Message.new_error(msg, 'org.bluez.Error.Failed', 'simulated registration failure'))
            return
        answer = await bus.call(Message(destination=msg.sender, path=msg.body[0],
            interface='org.bluez.Agent1', member='RequestAuthorization', signature='o', body=[PATH]))
        assert answer.message_type == MessageType.ERROR
        assert answer.error_name == 'org.bluez.Error.Canceled'
        assert 'policy not implemented' in answer.body[0]
        agent_manager.events.append('Agent1 exported and callable')
        await asyncio.sleep(.2)
        agent_manager.events.append('RegisterAgent reply')
        agent_manager.registered = True
        agent_manager.registrations += 1
        bus.send(Message.new_method_return(msg))
    def handler(msg):
        if (os.environ.get('ASHA_TEST_REQUIRE_AGENT') and msg.message_type == MessageType.METHOD_CALL
                and msg.member not in ('RegisterAgent', 'TestEvents', 'TestCounts')):
            agent_manager.events.append('BlueZ:' + str(msg.interface) + '.' + msg.member)
            if agent_manager.registrations == 0 and not os.environ.get('ASHA_TEST_ALLOW_AGENT_FAILURE'):
                agent_manager.events.append('VIOLATION: before registration')
                bus.send(Message.new_error(msg, 'org.bluez.Error.Failed', 'agent barrier violation'))
                return True
        if (msg.message_type == MessageType.METHOD_CALL and
            msg.interface == 'org.bluez.AgentManager1' and msg.member == 'RegisterAgent'):
            asyncio.create_task(register_agent(msg))
            return True

        if (msg.message_type == MessageType.METHOD_CALL and
            msg.interface == 'org.bluez.LEAdvertisingManager1' and
            msg.member == 'RegisterAdvertisement'):
            asyncio.create_task(register(msg))
            return True
    bus.add_message_handler(handler)
    await bus.request_name('org.bluez')
    print('READY', flush=True)
    await bus.wait_for_disconnect()

asyncio.run(main())

