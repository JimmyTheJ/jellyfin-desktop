const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

function fixture({ url = 'http://server/video.mp4', paused = false, settings = {} } = {}) {
    const calls = [];
    const handlers = new Map();
    const events = {
        on() {}, off() {}, trigger() {}
    };
    const client = {
        serverId: () => 'server',
        subscribe(types, receive) {
            assert.equal(types[0], 'GeneralCommand');
            handlers.set('GeneralCommand', receive);
            return () => handlers.delete('GeneralCommand');
        },
        reportPlaybackProgress(report) {
            calls.push(['report', report]);
            return Promise.resolve();
        }
    };
    class XMLHttpRequest { open() {} send() {} }
    const context = vm.createContext({
        console: { debug() {}, log() {}, warn() {}, error() {} },
        document: { addEventListener() {} },
        navigator: { platform: 'Linux', userAgent: 'Test' },
        URLSearchParams,
        XMLHttpRequest,
        Events: events,
        ApiClient: client,
        jmpNative: {
            setSettingValue: (...args) => calls.push(['setting', ...args]),
            playerRefreshAudioProcessing: () => calls.push(['refresh']),
            playerSetVolume() {}, playerSetMuted() {},
            playerLoad: (...args) => calls.push(['load', ...args]),
            playerPause: () => calls.push(['pause'])
        }
    });
    context.window = context;
    const replacements = {
        __SETTINGS_JSON__: JSON.stringify(settings),
        __APP_VERSION__: 'test', __SERVER_URL__: 'http://server',
        __WINDOW_DECORATIONS__: 'null', __WINDOW_DECORATION_OPTIONS__: '[]',
        __DEVICE_PROFILE_JSON__: '{}'
    };
    for (const name of ['native-shim.js', 'mpv-player-base.js', 'input-plugin.js']) {
        let source = fs.readFileSync(path.join(__dirname, '..', name), 'utf8');
        for (const [key, value] of Object.entries(replacements)) source = source.replaceAll(key, value);
        vm.runInContext(source, context, { filename: name });
    }
    const player = new context.MpvPlayerBase({ events, appHost: {}, appSettings: { get: () => 1, set() {} } });
    player._currentSrc = url;
    player._paused = paused;
    player.audioNormalizationMode = context.api.player.playbackAudioMode(url);
    const item = { Id: 'item', ServerId: 'server' };
    const pm = {
        getCurrentPlayer: () => player,
        getPlayerState: () => ({ NowPlayingItem: item, PlayState: { PositionTicks: 1000, IsPaused: paused } }),
        playMethod: () => 'Transcode', getAudioStreamIndex: () => 3,
        setAudioStreamIndex: index => calls.push(['reopen', index])
    };
    const plugin = new context._inputPlugin({ playbackManager: pm, inputManager: {} });
    plugin.attachRemoteCommands();
    const command = mode => handlers.get('GeneralCommand')({
        MessageType: 'GeneralCommand', Data: { Name: 'SetAudioNormalizationMode', Arguments: { Mode: mode } }
    });
    return { context, player, item, pm, plugin, calls, command, handlers };
}

test('remote normalization updates the native filter and reported mode without reopening', () => {
    const f = fixture();
    assert.equal(f.pm.getPlayerState().PlayState.AudioNormalizationMode, 'Off');
    for (const mode of ['Light', 'TvMovies', 'Night', 'Off']) {
        f.command(mode);
        assert.equal(f.pm.getPlayerState().PlayState.AudioNormalizationMode, mode);
        assert.equal(f.calls.at(-1)[1].AudioNormalizationMode, mode);
    }
    assert.equal(f.calls.filter(call => call[0] === 'refresh').length, 4);
    assert.equal(f.calls.filter(call => call[0] === 'reopen').length, 0);
    assert.equal(f.context.jmpInfo.settings.audio.audioCompression, '');
    assert.equal(f.context.jmpInfo.settings.audio.audioNormalization, '');
});

test('leaving server-encoded night mode reloads the same track and restores pause', async () => {
    const f = fixture({ url: 'http://server/video?AudioCompression=Night', paused: true, settings: { audioCompression: 'Night' } });
    f.command('Off');
    f.command('Light');
    assert.equal(f.calls.filter(call => call[0] === 'reopen').length, 1);
    assert.equal(f.pm.getPlayerState().PlayState.AudioNormalizationMode, 'Night');
    const loaded = f.player.setCurrentSrc({ url: 'http://server/video', item: f.item });
    f.context.api.player.playing();
    await loaded;
    assert.equal(f.pm.getPlayerState().PlayState.AudioNormalizationMode, 'Light');
    assert.equal(f.calls.at(-1)[0], 'pause');
});

test('invalid commands and commands for a different server cannot change audio', () => {
    const f = fixture();
    f.command('invalid');
    f.item.ServerId = 'other';
    f.command('Night');
    assert.equal(f.calls.length, 0);
    f.plugin.destroy();
    assert.equal(f.handlers.size, 0);
    assert.equal(f.pm.getPlayerState().PlayState.AudioNormalizationMode, undefined);
});

test('relative volume uses the active player and reports the resulting volume while paused', async () => {
    const f = fixture({ paused: true });
    const adjust = Delta => f.handlers.get('GeneralCommand')({
        MessageType: 'GeneralCommand', Data: { Name: 'AdjustVolume', Arguments: { Delta } }
    });
    f.player.setVolume(39);
    assert.equal(f.pm.getPlayerState().PlayState.SupportsVolumeAdjustment, true);
    adjust('3');
    assert.equal(f.player.getVolume(), 42);
    adjust('3');
    await f.plugin.volumeReport;
    assert.equal(f.calls.at(-1)[1].VolumeLevel, 45);
    f.player.setVolume(26);
    adjust('-3');
    await f.plugin.volumeReport;
    assert.equal(f.calls.at(-1)[1].VolumeLevel, 23);
    adjust('-100');
    assert.equal(f.player.getVolume(), 0);
    adjust('100');
    adjust('3');
    assert.equal(f.player.getVolume(), 100);
    adjust('-101');
    adjust('-1.2');
    f.item.ServerId = 'other';
    adjust('-3');
    assert.equal(f.player.getVolume(), 100);
});
