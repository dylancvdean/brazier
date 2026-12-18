const fs = require('node:fs');
const path = require('node:path');
const { IOSConfig, withDangerousMod, withMainApplication, withXcodeProject } = require('expo/config-plugins');

const sources = path.join(__dirname, 'voice');
const iosSource = 'BrazierVoice.m';
const androidSource = 'BrazierVoice.kt';

module.exports = function withVoice(config) {
  config = withXcodeProject(config, (config) => {
    const projectName = IOSConfig.XcodeUtils.getProjectName(config.modRequest.projectRoot);
    const target = path.join(config.modRequest.platformProjectRoot, projectName, iosSource);
    fs.copyFileSync(path.join(sources, iosSource), target);
    if (!config.modResults.hasFile(`${projectName}/${iosSource}`)) {
      IOSConfig.XcodeUtils.addBuildSourceFileToGroup({
        filepath: `${projectName}/${iosSource}`,
        groupName: projectName,
        project: config.modResults,
      });
    }
    return config;
  });
  config = withDangerousMod(config, ['android', (config) => {
    const directory = path.join(config.modRequest.platformProjectRoot, 'app/src/main/java/ai/brazier/mobile');
    fs.mkdirSync(directory, { recursive: true });
    fs.copyFileSync(path.join(sources, androidSource), path.join(directory, androidSource));
    return config;
  }]);
  return withMainApplication(config, (config) => {
    if (config.modResults.language !== 'kt') {
      throw new Error('The voice plugin requires a Kotlin MainApplication.');
    }
    let source = config.modResults.contents;
    const packages = 'PackageList(this).packages.apply {';
    if (!source.includes(packages)) {
      throw new Error('Expo MainApplication template changed; review the voice registration.');
    }
    if (!source.includes('BrazierVoicePackage()')) {
      source = source.replace(packages, `${packages}\n              add(BrazierVoicePackage())`);
    }

    config.modResults.contents = source;
    return config;
  });
};
