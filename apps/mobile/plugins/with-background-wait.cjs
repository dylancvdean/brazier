const fs = require('node:fs');
const path = require('node:path');
const { IOSConfig, withXcodeProject } = require('expo/config-plugins');

const source = 'BrazierBackgroundWait.m';

// Leaves one request to the paired host with iOS while the app is suspended,
// and posts a notification when the host answers that its job is done. It
// relies on the certificate check in the TLS pinning plugin.
module.exports = function withBackgroundWait(config) {
  return withXcodeProject(config, (config) => {
    const projectName = IOSConfig.XcodeUtils.getProjectName(config.modRequest.projectRoot);
    const target = path.join(config.modRequest.platformProjectRoot, projectName, source);
    fs.copyFileSync(path.join(__dirname, 'background-wait', source), target);
    if (!config.modResults.hasFile(`${projectName}/${source}`)) {
      IOSConfig.XcodeUtils.addBuildSourceFileToGroup({
        filepath: `${projectName}/${source}`,
        groupName: projectName,
        project: config.modResults,
      });
    }
    return config;
  });
};
