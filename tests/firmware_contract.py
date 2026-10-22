import ast
import io
import json
from pathlib import Path
from types import SimpleNamespace
import unittest


ROOT = Path(__file__).resolve().parents[1]
FIXTURES = json.loads((ROOT / 'tests/fixtures/firmware_protocol.json').read_text())
CONFIG = SimpleNamespace()
exec(compile((ROOT / 'firmware/config.py').read_text(), 'firmware/config.py', 'exec'), vars(CONFIG))


def definitions(filename, namespace):
    path = ROOT / 'firmware' / filename
    tree = ast.parse(path.read_text(encoding='utf-8-sig'), filename=str(path))
    selected = [node for node in tree.body if isinstance(node, (ast.FunctionDef, ast.ClassDef))]
    exec(compile(ast.Module(body=selected, type_ignores=[]), str(path), 'exec'), namespace)
    return SimpleNamespace(**namespace)


class Display:
    def __init__(self):
        self.buffer = bytearray(512)
        self.lines = []

    def fill(self, color):
        self.buffer[:] = bytes([255 if color else 0]) * 512

    def text(self, text, horizontal, vertical, color):
        self.lines.append((text, horizontal, vertical, color))

    def show_changed(self):
        pass


class Protocol:
    def __init__(self):
        self.messages = []

    def send(self, message):
        self.messages.append(message)


class FirmwareContract(unittest.TestCase):
    def setUp(self):
        import binascii
        self.display = Display()
        rendering = definitions('display_control.py', {'config': CONFIG, 'binascii': binascii})
        self.main = definitions('main.py', {
            'config': CONFIG,
            'ticks_diff': lambda later, earlier: later - earlier,
            'apply_display_command': rendering.apply_display_command,
            'draw_boot': lambda display: None,
        })
        self.main.handle_command.__globals__['init_ready_display'] = lambda previous=None: (self.display, None)

    def test_boot_metadata_matches_desktop_fixture(self):
        self.assertEqual(self.main.hello_message(True, None), FIXTURES['events'][0])

    def test_all_desktop_commands_are_accepted_by_unchanged_firmware(self):
        for command in FIXTURES['commands']:
            with self.subTest(command=command['type'], mode=command.get('mode')):
                protocol = Protocol()
                self.main.handle_command(protocol, self.display, None, command)
                self.assertFalse(any(message['type'] == 'error' for message in protocol.messages))
                if command['type'] == 'ping':
                    self.assertEqual(protocol.messages, [{'type': 'pong'}])
                elif command['type'] == 'disconnect':
                    self.assertEqual(protocol.messages, [])
                else:
                    self.assertEqual(protocol.messages[0]['type'], 'ack')

    def test_reconnect_newline_recovers_an_incomplete_json_frame(self):
        incoming = io.StringIO('{"type":"display","data":"partial\n\n{"type":"ping"}\n')
        outgoing = io.StringIO()
        module = definitions('protocol.py', {
            'json': json,
            'select': None,
            'sys': SimpleNamespace(stdin=incoming, stdout=outgoing),
        })
        protocol = module.SerialProtocol()
        protocol.poller = SimpleNamespace(poll=lambda timeout: incoming.tell() < len(incoming.getvalue()))
        self.assertEqual(protocol.read_commands(), [{'type': 'ping'}])
        errors = [json.loads(line) for line in outgoing.getvalue().splitlines()]
        self.assertEqual(len(errors), 1)
        self.assertEqual(errors[0]['type'], 'error')
        self.assertEqual(errors[0]['where'], 'serial_rx')

    def test_every_matrix_event_matches_desktop_fixture(self):
        inputs = definitions('inputs.py', {'config': CONFIG, 'ticks_diff': lambda later, earlier: later - earlier})
        for expected in (event for event in FIXTURES['events'] if event['type'] == 'key'):
            keyboard = inputs.MatrixKeyboard.__new__(inputs.MatrixKeyboard)
            before = [False] * 12
            after = before.copy()
            pressed = expected['event'] == 'down'
            before[expected['key'] - 1] = not pressed
            after[expected['key'] - 1] = pressed
            keyboard.stable_state = tuple(before)
            keyboard.raw_state = tuple(after)
            keyboard.raw_changed_at = 0
            keyboard.read_state = lambda: tuple(after)
            self.assertEqual(keyboard.poll(100), [expected])

    def test_encoder_events_match_desktop_fixture(self):
        inputs = definitions('inputs.py', {'config': CONFIG})
        for expected in (event for event in FIXTURES['events'] if event['type'] == 'encoder'):
            encoder = inputs.Encoder.__new__(inputs.Encoder)
            encoder.reported_position = expected['position']
            encoder.poll_turn = lambda: expected.get('delta', 0)
            encoder.poll_button = lambda now: expected.get('pressed')
            self.assertEqual(encoder.poll(100), [expected])

    def test_long_hold_sends_the_original_down_then_synthetic_up(self):
        toggle = self.main.HoldModeToggle(1, CONFIG.SECRET_HOLD_MS)
        down = next(event for event in FIXTURES['events'] if event.get('key') == 1 and event.get('event') == 'down')
        self.assertEqual(toggle.handle_event(down, 0), (down,))
        self.assertIsNone(toggle.triggered(CONFIG.SECRET_HOLD_MS - 1))
        self.assertEqual(toggle.triggered(CONFIG.SECRET_HOLD_MS), dict(down, event='up'))
        self.assertEqual(toggle.handle_event(dict(down, event='up'), 800), ())


if __name__ == '__main__':
    unittest.main()
