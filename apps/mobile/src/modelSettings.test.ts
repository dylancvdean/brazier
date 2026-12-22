import assert from 'node:assert/strict';
import test from 'node:test';
import {
  defaultLabel, emptyProfile, fieldGroups, groupCount, listText, modelKindFor, numberText, parseList, parseNumber, profileCount,
  profileIsEmpty, sameProfile, withField, type Field, type FieldContext, type ListField, type NumberField,
} from './modelSettings.ts';

const none = { settings: null, hardware: null };
const context = (modelId: string, engine: string, defaults: FieldContext['defaults'] = none): FieldContext =>
  ({ modelId, engine, kind: modelKindFor(modelId), defaults });
const keys = (ctx: FieldContext) => fieldGroups(ctx).flatMap((group) => group.fields.map((field) => field.key));
const field = (ctx: FieldContext, key: string) =>
  fieldGroups(ctx).flatMap((group) => group.fields).find((entry) => entry.key === key) as Field;

test('a model takes the settings of its kind', () => {
  assert.equal(modelKindFor('gguf:org/repo/model.gguf'), 'text');
  assert.equal(modelKindFor('sdcpp-image:flux'), 'image');
  assert.equal(modelKindFor('sdcpp-video:wan'), 'video');
  assert.equal(modelKindFor('whisper:base'), 'transcription');
  assert.equal(modelKindFor('streaming-asr:nemotron'), 'transcription');
  assert.equal(modelKindFor('vllm-omni:v1'), 'voice');
  assert.equal(modelKindFor('fish-mlx:v1'), 'voice');
});

test('only the engine that takes a flag is offered it', () => {
  const llama = keys(context('gguf:a/b.gguf', 'llama.cpp'));
  const mlx = keys(context('mlx:a/b', 'mlx-lm'));
  const remote = keys(context('remote:srv/model', 'remote'));
  for (const key of ['context_size', 'gpu_layers', 'chat_template', 'speculative_draft_model', 'typical_p', 'dry_multiplier', 'loras', 'extra_args']) {
    assert.ok(llama.includes(key), key);
  }
  assert.ok(mlx.includes('repeat_penalty') && mlx.includes('loras') && mlx.includes('extra_args'));
  assert.ok(!mlx.includes('context_size') && !mlx.includes('typical_p') && !mlx.includes('parallel_subagents'));
  assert.ok(remote.includes('temperature') && remote.includes('subagent_model'));
  assert.ok(!remote.includes('loras') && !remote.includes('extra_args') && !remote.includes('repeat_penalty'));
  // No field is offered twice, since each is saved under its key.
  for (const list of [llama, mlx, remote]) assert.equal(new Set(list).size, list.length);
});

test('video models add frames and frame rate to the image fields', () => {
  const image = keys(context('sdcpp-image:flux', 'stable-diffusion.cpp'));
  const video = keys(context('sdcpp-video:wan', 'stable-diffusion.cpp'));
  assert.ok(!image.includes('video_frames') && video.includes('video_frames') && video.includes('fps'));
  assert.ok(image.includes('control_nets') && image.includes('negative_prompt'));
});

test('the streaming recogniser is offered lookahead alone', () => {
  assert.deepEqual(keys(context('streaming-asr:nemotron', 'streaming-asr')), ['lookahead']);
  assert.ok(keys(context('whisper:base', 'whisper.cpp')).includes('beam_size'));
});

test('an unset field shows what the host would use', () => {
  const defaults = { settings: { temperature: 0.699999988079071, context_size: 8192, flash_attention: 'auto', kv_cache_type_k: 'q8_0' }, hardware: null };
  const ctx = context('gguf:a/b.gguf', 'llama.cpp', defaults);
  assert.equal(defaultLabel(field(ctx, 'temperature')), '0.7');
  assert.equal(defaultLabel(field(ctx, 'context_size')), '8192');
  assert.equal(defaultLabel(field(ctx, 'max_tokens')), 'Model default');
  assert.equal(defaultLabel(field(ctx, 'flash_attention')), 'Default · auto');
  assert.equal(defaultLabel(field(ctx, 'kv_cache_type_k')), 'Default · q8_0');
  assert.equal(defaultLabel(field(ctx, 'mlock')), 'Default');
  assert.equal(defaultLabel(field(ctx, 'top_k')), 'Default');
});

test('an integrated GPU on Vulkan gets the smaller video defaults', () => {
  const integrated = { settings: { target: 'auto' }, hardware: { amd_apu: true, recommended_target: 'vulkan' } };
  const video = context('sdcpp-video:wan', 'stable-diffusion.cpp', integrated);
  assert.equal(defaultLabel(field(video, 'height')), '320');
  assert.equal(defaultLabel(field(video, 'video_frames')), '17');
  assert.equal(defaultLabel(field(video, 'auto_fit')), 'Default · off');
  const discrete = context('sdcpp-video:wan', 'stable-diffusion.cpp', { settings: { target: 'cuda' }, hardware: {} });
  assert.equal(defaultLabel(field(discrete, 'height')), '512');
  assert.equal(defaultLabel(field(discrete, 'auto_fit')), 'Default · on');
});

test('a number is checked against what the host accepts', () => {
  const temperature: NumberField = { type: 'number', key: 'temperature', label: 'Temperature', min: 0, max: 2, decimal: true };
  const layers: NumberField = { type: 'number', key: 'gpu_layers', label: 'GPU layers', min: -1, max: 999 };
  const threads: NumberField = { type: 'number', key: 'threads', label: 'Threads', min: 1 };
  assert.deepEqual(parseNumber(temperature, ''), { value: null });
  assert.deepEqual(parseNumber(temperature, ' 0.7 '), { value: 0.7 });
  assert.deepEqual(parseNumber(temperature, '0,7'), { value: 0.7 });
  assert.deepEqual(parseNumber(temperature, '3'), { error: 'Enter a number from 0 to 2.' });
  assert.deepEqual(parseNumber(temperature, 'warm'), { error: 'Enter a number.' });
  assert.deepEqual(parseNumber(temperature, '1e1'), { error: 'Enter a number.' });
  assert.deepEqual(parseNumber(layers, '-1'), { value: -1 });
  assert.deepEqual(parseNumber(layers, '1.5'), { error: 'Enter a whole number.' });
  assert.deepEqual(parseNumber(threads, '0'), { error: 'Enter 1 or more.' });
  assert.deepEqual(parseNumber(threads, '-'), { error: 'Enter a number.' });
});

test('a number the host rounded to single precision is shown as it was typed', () => {
  assert.equal(numberText(0.30000001192092896), '0.3');
  assert.equal(numberText(4096), '4096');
  assert.equal(numberText(-1), '-1');
  assert.equal(numberText(1234567890), '1234567890');
});

test('lists are saved as their parts', () => {
  const stop: ListField = { type: 'list', key: 'stop', label: 'Stop sequences', separator: 'comma' };
  const args: ListField = { type: 'list', key: 'extra_args', label: 'Arguments', separator: 'space' };
  assert.deepEqual(parseList(stop, '</s>, User: ,,'), ['</s>', 'User:']);
  assert.deepEqual(parseList(args, ' --flag  value\n'), ['--flag', 'value']);
  assert.equal(listText(stop, ['a', 'b']), 'a, b');
  assert.equal(listText(args, ['--flag', 'value']), '--flag value');
  assert.equal(listText(args, undefined), '');
});

test('clearing a field removes it, so the profile is empty again', () => {
  let profile = withField(emptyProfile('text'), 'temperature', 0.2);
  profile = withField(profile, 'stop', ['x']);
  profile = withField(profile, 'mlock', false);
  assert.equal(profileCount(profile), 3);
  assert.ok(sameProfile(profile, { kind: 'text', mlock: false, stop: ['x'], temperature: 0.2 }));
  assert.ok(!sameProfile(profile, { kind: 'text', mlock: true, stop: ['x'], temperature: 0.2 }));
  profile = withField(withField(withField(profile, 'temperature', null), 'stop', []), 'mlock', null);
  assert.deepEqual(profile, { kind: 'text' });
  assert.ok(profileIsEmpty(profile));
  assert.ok(sameProfile(profile, { kind: 'text', stop: [], temperature: null }));
  assert.equal(profileCount(undefined), 0);
});

test('a group counts the fields set in it', () => {
  const [sampling, , reasoning] = fieldGroups(context('gguf:a/b.gguf', 'llama.cpp'));
  const profile = { kind: 'text' as const, temperature: 0.1, top_k: 0, enable_reasoning: false, stop: [] };
  assert.equal(groupCount(sampling, profile), 2);
  assert.equal(groupCount(reasoning, profile), 1);
});
