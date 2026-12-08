package wtf.iskra.research

import android.content.Context
import dev.ipf.marmotkit.MarmotAndroid
import dev.ipf.marmotkit.marmotDeploymentNeutral

fun checkMarmotBindings(context: Context) {
    MarmotAndroid.initialize(context)
    val deployment = marmotDeploymentNeutral()
    check(deployment.newGroupMediaEndpoints.isEmpty())
}
