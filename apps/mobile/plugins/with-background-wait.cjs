const fs = require('node:fs');
const path = require('node:path');
const {
  AndroidConfig,
  IOSConfig,
  withAndroidManifest,
  withDangerousMod,
  withMainApplication,
  withXcodeProject,
} = require('expo/config-plugins');

const sources = path.join(__dirname, 'background-wait');
const iosSource = 'BrazierBackgroundWait.m';
const androidSources = ['BrazierBackgroundWait.kt', 'BrazierBackgroundWaitService.kt'];
const androidPermissions = [
  'android.permission.FOREGROUND_SERVICE',
  'android.permission.FOREGROUND_SERVICE_DATA_SYNC',
  'android.permission.POST_NOTIFICATIONS',
];
const androidServiceName = 'ai.brazier.mobile.BrazierBackgroundWaitService';

// Holds keyed ?wait=3600 requests while the app is suspended (iOS background
// URLSession, Android dataSync Foreground Service), relying on the certificate
// check in the TLS pinning plugin, and posts completion notifications with
// deep-link metadata when each job finishes.
module.exports = function withBackgroundWait(config) {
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
    for (const file of androidSources) {
      fs.copyFileSync(path.join(sources, file), path.join(directory, file));
    }
    return config;
  }]);

  config = withMainApplication(config, (config) => {
    if (config.modResults.language !== 'kt') {
      throw new Error('The background wait plugin requires a Kotlin MainApplication.');
    }
    let source = config.modResults.contents;
    const packages = 'PackageList(this).packages.apply {';
    if (!source.includes(packages)) {
      throw new Error('Expo MainApplication template changed; review the background wait registration.');
    }
    if (!source.includes('BrazierBackgroundWaitPackage()')) {
      source = source.replace(packages, `${packages}\n              add(BrazierBackgroundWaitPackage())`);
    }
    config.modResults.contents = source;
    return config;
  });

  return withAndroidManifest(config, (config) => {
    const manifest = config.modResults;
    for (const permission of androidPermissions) {
      AndroidConfig.Permissions.addPermission(manifest, permission);
    }
    const application = AndroidConfig.Manifest.getMainApplicationOrThrow(manifest);
    application.service = application.service || [];
    const exists = application.service.some(
      (service) => service.$ && service.$['android:name'] === androidServiceName,
    );
    if (!exists) {
      application.service.push({
        $: {
          'android:name': androidServiceName,
          'android:exported': 'false',
          'android:foregroundServiceType': 'dataSync',
        },
      });
    }
    return config;
  });
};
