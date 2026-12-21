const path = require('node:path');
const { getDefaultConfig } = require('expo/metro-config');

const config = getDefaultConfig(__dirname);
config.watchFolders.push(path.resolve(__dirname, '../../packages/pairing'), path.resolve(__dirname, '../../packages/theme'), path.resolve(__dirname, '../../assets'), path.resolve(__dirname, '../../model-recipes'));

module.exports = config;
